// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP, gRPC and `tls` brokers against real local upstreams
//! (`specs/Sensitive-Data-Sources.md` § "Authenticated endpoints as
//! implemented (SDS10)").
//!
//! The upstreams are real servers on loopback: a hyper HTTP/1.1 service, a
//! hyper HTTP/2 service answering gRPC-framed calls with trailers, and a
//! rustls server that requires a client certificate issued by a test CA
//! (`rcgen`). The clients are hyper (HTTP/1.1 and HTTP/2 with prior
//! knowledge, as gRPC clients use for `http://` URLs) and raw TCP, so a test
//! can send a request path no client library would normalize. Nothing is
//! mocked but the session gate; the header of `support` says why.
//!
//! Every token, certificate and record is an invented fixture.

mod support;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_config_types::data_sources::{
    CredentialReference, EndpointBudget, EndpointProtocol, EndpointSource, EndpointUpstream,
    OperationPattern, SourceAgentPolicy, UpstreamTlsMode,
};
use ah_endpoint_broker::{ApprovalOutcome, AuditKind, BrokerOptions, EndpointBroker, Secret};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use support::{Approver, RecordingGate, TOKEN, contains};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The API token the broker injects: the credential that must never reach
/// the session.
const API_TOKEN: &str = "fixture-api-token-c41d9e7b2f";

/// What the upstream saw of one request.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    #[allow(dead_code, reason = "kept for failure messages")]
    path: String,
    authorization: Option<String>,
    headers: Vec<String>,
}

type SeenLog = Arc<Mutex<Vec<Seen>>>;

/// An HTTP/1.1 upstream: `/v1/items` (GET lists, POST "creates"),
/// `/echo-headers` (returns the request headers in the body and the
/// authorization in a response header, as a debug endpoint might), `/big`
/// (10 000 bytes).
async fn http_upstream() -> (SocketAddr, SeenLog) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: SeenLog = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let log = log.clone();
                    async move {
                        let authorization = request
                            .headers()
                            .get("authorization")
                            .map(|v| v.to_str().unwrap_or_default().to_string());
                        let headers: Vec<String> = request
                            .headers()
                            .iter()
                            .map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or_default()))
                            .collect();
                        log.lock().unwrap().push(Seen {
                            method: request.method().to_string(),
                            path: request.uri().path().to_string(),
                            authorization: authorization.clone(),
                            headers: headers.clone(),
                        });
                        let mut response = match request.uri().path() {
                            "/echo-headers" => {
                                let mut response =
                                    Response::new(Full::new(Bytes::from(headers.join("\n"))));
                                if let Some(auth) = authorization {
                                    response
                                        .headers_mut()
                                        .insert("x-echo-authorization", auth.parse().unwrap());
                                }
                                response
                            }
                            "/big" => Response::new(Full::new(Bytes::from(vec![b'x'; 10_000]))),
                            _ => Response::new(Full::new(Bytes::from_static(
                                b"[\"item-1\",\"item-2\"]",
                            ))),
                        };
                        if response.status().is_success() && request_is_post(&log) {
                            *response.status_mut() = hyper::StatusCode::CREATED;
                        }
                        Ok::<_, Infallible>(response)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

fn request_is_post(log: &SeenLog) -> bool {
    log.lock().unwrap().last().is_some_and(|seen| seen.method == "POST")
}

fn http_endpoint(
    upstream: SocketAddr,
    configure: impl FnOnce(&mut EndpointSource),
) -> EndpointSource {
    let mut endpoint = EndpointSource {
        source: "endpoint:fixture-api".into(),
        name: "fixture-api".into(),
        protocol: EndpointProtocol::Http,
        upstream: EndpointUpstream::Http {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: upstream.port(),
            base_path: String::new(),
        },
        credential: CredentialReference {
            name: "fixture-api".into(),
        },
        upstream_tls: UpstreamTlsMode::Disable,
        upstream_ca: None,
        auth_header: "authorization".into(),
        read_only: true,
        allowed_operations: ["GET /v1/*", "POST /v1/*", "GET /echo-headers", "GET /big"]
            .into_iter()
            .map(|p| OperationPattern::parse(p).unwrap())
            .collect(),
        allow_dynamic: false,
        budget: EndpointBudget {
            rows_per_hour: 0,
            bytes_per_hour: 1024 * 1024,
        },
        agent: SourceAgentPolicy::granted(),
    };
    configure(&mut endpoint);
    endpoint
}

/// One HTTP/1.1 request to the broker: status, headers and body (`None` when
/// the body broke off).
async fn http_request(
    broker: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra: &[(&str, &str)],
) -> (u16, hyper::HeaderMap, Option<Vec<u8>>) {
    let stream = tokio::net::TcpStream::connect(broker).await.unwrap();
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(connection);
    let mut builder = Request::builder().method(method).uri(path).header("host", "broker");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("AhSessionToken {token}"));
    }
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    // A response that broke off before its headers is status 0.
    let Ok(response) = sender.send_request(builder.body(Full::new(Bytes::new())).unwrap()).await
    else {
        return (0, hyper::HeaderMap::new(), None);
    };
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.ok().map(|b| b.to_bytes().to_vec());
    (status, headers, body)
}

/// A request line sent as is over TCP, so its path reaches the broker
/// exactly as written.
async fn raw_request(broker: SocketAddr, path: &str, extra_headers: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(broker).await.unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: broker\r\nauthorization: AhSessionToken {TOKEN}\r\n{extra_headers}connection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

/// The HTTP broker authenticates the session, injects the credential in
/// place of the session's token, enforces the read-only method rule and the
/// allowlist, refuses ambiguous paths and upgrades, scrubs an echoed
/// credential, and cuts a response off at the byte budget.
#[tokio::test(flavor = "multi_thread")]
async fn http_broker_injects_the_credential_and_enforces_the_policy() {
    let (upstream, seen) = http_upstream().await;
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        http_endpoint(upstream, |_| {}),
        Secret::new(API_TOKEN.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    assert_eq!(broker.url(), format!("http://{}", broker.local_addr()));
    let addr = broker.local_addr();

    // No token, or another session's: 401, nothing forwarded.
    for token in [None, Some("another-session-token")] {
        let (status, _, _) = http_request(addr, "GET", "/v1/items", token, &[]).await;
        assert_eq!(status, 401);
    }
    assert!(seen.lock().unwrap().is_empty());

    // A granted read: the upstream sees the credential, never the token.
    let (status, _, body) = http_request(addr, "GET", "/v1/items?page=2", Some(TOKEN), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body.unwrap(), b"[\"item-1\",\"item-2\"]");
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(
            last.authorization.as_deref(),
            Some(format!("Bearer {API_TOKEN}").as_str())
        );
        assert!(
            last.headers.iter().all(|h| !h.contains(TOKEN)),
            "the session token went upstream"
        );
    }
    assert_eq!(gate.first_uses(), 1);

    // A write on a read-only endpoint, though allowlisted: 403, not sent.
    let before = seen.lock().unwrap().len();
    let (status, _, body) = http_request(addr, "POST", "/v1/items", Some(TOKEN), &[]).await;
    assert_eq!(status, 403);
    assert!(String::from_utf8(body.unwrap()).unwrap().contains("read-only"));
    // Not allowlisted, an upgrade, and ambiguous paths: refused.
    let (status, _, _) = http_request(addr, "GET", "/admin", Some(TOKEN), &[]).await;
    assert_eq!(status, 403);
    let response = raw_request(addr, "/v1/items", "upgrade: websocket\r\n").await;
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "an upgrade: {response}"
    );
    for path in [
        "/v1/../admin",
        "/v1/%2e%2e/admin",
        "/v1/..%2fadmin",
        "//v1/items",
        "/v1/.%2E/admin",
        "/v1/..;/admin",
    ] {
        let response = raw_request(addr, path, "").await;
        assert!(response.starts_with("HTTP/1.1 400"), "{path}: {response}");
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        before,
        "nothing refused reached the upstream"
    );

    // A GET the read-only rule admits cannot ask the upstream to treat it as
    // another method.
    let overrides = [
        ("x-http-method-override", "DELETE"),
        ("x-http-method", "DELETE"),
        ("x-method-override", "DELETE"),
    ];
    let (status, _, _) = http_request(addr, "GET", "/v1/items", Some(TOKEN), &overrides).await;
    assert_eq!(status, 200);
    {
        let seen = seen.lock().unwrap();
        let headers = &seen.last().unwrap().headers;
        assert!(
            headers.iter().all(|h| !h.to_ascii_lowercase().contains("method")),
            "a method override reached the upstream: {headers:?}"
        );
    }

    // A debug endpoint that echoes the request headers does not hand the
    // session the credential, even when the session asks for a compressed
    // body the scan could not read: the upstream is asked for identity.
    let (status, headers, body) = http_request(
        addr,
        "GET",
        "/echo-headers",
        Some(TOKEN),
        &[("accept-encoding", "gzip, br")],
    )
    .await;
    {
        let seen = seen.lock().unwrap();
        let headers = &seen.last().unwrap().headers;
        assert!(
            headers.iter().any(|h| h == "accept-encoding: identity"),
            "the upstream may compress the body: {headers:?}"
        );
    }
    assert_eq!(status, 200);
    let body = body.unwrap();
    assert!(
        !contains(&body, API_TOKEN.as_bytes()),
        "the echoed body carries the credential"
    );
    assert!(
        contains(&body, b"authorization: ****"),
        "the echo is masked in place"
    );
    for value in headers.values() {
        assert!(
            !contains(value.as_bytes(), API_TOKEN.as_bytes()),
            "an echoed header carries the credential"
        );
    }

    // Audit: every decision, with the method and path, never the credential.
    let serialized = serde_json::to_string(&gate.events()).unwrap();
    assert!(!serialized.contains(API_TOKEN));
    assert!(
        gate.operations()
            .iter()
            .any(|e| e.shape.as_deref() == Some("GET /v1/items") && e.admitted)
    );
    assert!(
        gate.operations()
            .iter()
            .any(|e| e.shape.as_deref() == Some("POST /v1/items") && !e.admitted)
    );

    // The byte budget cuts a response off at the limit, and then refuses.
    let small_gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let small = EndpointBroker::start(
        http_endpoint(upstream, |e| e.budget.bytes_per_hour = 4_000),
        Secret::new(API_TOKEN.as_bytes().to_vec()),
        small_gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let (status, _, body) = http_request(small.local_addr(), "GET", "/big", Some(TOKEN), &[]).await;
    assert!(matches!(status, 0 | 200), "{status}");
    assert!(body.is_none(), "the body was not cut off at the budget");
    let (status, _, _) =
        http_request(small.local_addr(), "GET", "/v1/items", Some(TOKEN), &[]).await;
    assert_eq!(status, 429, "the spent budget refuses");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(small_gate.events().iter().any(|e| e.kind == AuditKind::Usage && !e.admitted));
}

/// A gRPC upstream (HTTP/2, prior knowledge) answering every call with one
/// gRPC frame and `grpc-status: 0` in the trailers.
async fn grpc_upstream() -> (SocketAddr, SeenLog) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: SeenLog = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let log = log.clone();
                    async move {
                        log.lock().unwrap().push(Seen {
                            method: request.method().to_string(),
                            path: request.uri().path().to_string(),
                            authorization: request
                                .headers()
                                .get("authorization")
                                .map(|v| v.to_str().unwrap_or_default().to_string()),
                            headers: Vec::new(),
                        });
                        let _ = request.into_body().collect().await;
                        // A length-prefixed message: no compression, 5 bytes.
                        let message = Bytes::from_static(b"\x00\x00\x00\x00\x05hello");
                        let mut trailers = hyper::HeaderMap::new();
                        trailers.insert("grpc-status", "0".parse().unwrap());
                        let mut response = Response::new(GrpcReply {
                            data: Some(message),
                            trailers: Some(trailers),
                        });
                        response
                            .headers_mut()
                            .insert("content-type", "application/grpc".parse().unwrap());
                        Ok::<_, Infallible>(response)
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

/// One gRPC reply: a data frame, then the trailers.
struct GrpcReply {
    data: Option<Bytes>,
    trailers: Option<hyper::HeaderMap>,
}

impl http_body::Body for GrpcReply {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if let Some(data) = self.data.take() {
            return std::task::Poll::Ready(Some(Ok(Frame::data(data))));
        }
        std::task::Poll::Ready(self.trailers.take().map(|t| Ok(Frame::trailers(t))))
    }
}

/// The gRPC broker admits allowlisted calls with the credential injected
/// and refuses every other call (read-only cannot be judged per call), with
/// gRPC status codes, before the upstream sees it.
#[tokio::test(flavor = "multi_thread")]
async fn grpc_broker_admits_only_allowlisted_calls() {
    let (upstream, seen) = grpc_upstream().await;
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        http_endpoint(upstream, |e| {
            e.protocol = EndpointProtocol::Grpc;
            e.source = "endpoint:fixture-grpc".into();
            e.allowed_operations = vec![OperationPattern::parse("/fixture.Items/List").unwrap()];
        }),
        Secret::new(API_TOKEN.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let stream = tokio::net::TcpStream::connect(broker.local_addr()).await.unwrap();
    let (sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(connection);
    let call = |path: &str, content_type: &str, token: &str| {
        let mut sender = sender.clone();
        let request = Request::builder()
            .method("POST")
            .uri(format!("http://broker{path}"))
            .header("content-type", content_type)
            .header("te", "trailers")
            .header("authorization", format!("AhSessionToken {token}"))
            .body(Full::new(Bytes::from_static(b"\x00\x00\x00\x00\x00")))
            .unwrap();
        async move {
            let response = sender.send_request(request).await.unwrap();
            let status =
                response.headers().get("grpc-status").map(|v| v.to_str().unwrap().to_string());
            let collected = response.into_body().collect().await.unwrap();
            let trailer_status = collected
                .trailers()
                .and_then(|t| t.get("grpc-status"))
                .map(|v| v.to_str().unwrap().to_string());
            (status.or(trailer_status), collected.to_bytes().to_vec())
        }
    };
    let (status, body) = call("/fixture.Items/List", "application/grpc", TOKEN).await;
    assert_eq!(status.as_deref(), Some("0"));
    assert_eq!(body, b"\x00\x00\x00\x00\x05hello");
    assert_eq!(
        seen.lock().unwrap().last().unwrap().authorization.as_deref(),
        Some(format!("Bearer {API_TOKEN}").as_str())
    );
    let (status, _) = call("/fixture.Items/Delete", "application/grpc", TOKEN).await;
    assert_eq!(status.as_deref(), Some("7"), "PERMISSION_DENIED");
    let (status, _) = call("/fixture.Items/List", "application/json", TOKEN).await;
    assert_eq!(
        status.as_deref(),
        Some("3"),
        "INVALID_ARGUMENT for a non-gRPC request"
    );
    let (status, _) = call("/fixture.Items/List", "application/grpc", "wrong").await;
    assert_eq!(status.as_deref(), Some("16"), "UNAUTHENTICATED");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "only the allowlisted call reached the upstream"
    );
    assert!(
        gate.operations()
            .iter()
            .any(|e| e.shape.as_deref() == Some("/fixture.Items/Delete") && !e.admitted)
    );
}

/// A CA, a server certificate for `localhost` and a client certificate.
struct Pki {
    ca_pem: String,
    server: rcgen::CertifiedKey,
    client_pem: String,
}

fn pki() -> Pki {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Fixture CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let server_key = rcgen::KeyPair::generate().unwrap();
    let server = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&server_key, &ca, &ca_key)
        .unwrap();
    let client_key = rcgen::KeyPair::generate().unwrap();
    let mut client_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    client_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "fixture-client");
    let client = client_params.signed_by(&client_key, &ca, &ca_key).unwrap();
    Pki {
        ca_pem: ca.pem(),
        server: rcgen::CertifiedKey {
            cert: server,
            key_pair: server_key,
        },
        client_pem: format!("{}{}", client.pem(), client_key.serialize_pem()),
    }
}

/// A TLS server that requires a client certificate from the fixture CA and
/// answers each line `PING` with `PONG`.
async fn tls_upstream(pki: &Pki) -> SocketAddr {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            rustls_pemfile::certs(&mut pki.ca_pem.as_bytes()).next().unwrap().unwrap(),
        ))
        .unwrap();
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![pki.server.cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                pki.server.key_pair.serialize_der(),
            )),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut buf = [0u8; 5];
                if tls.read_exact(&mut buf).await.is_ok() && &buf == b"PING\n" {
                    let _ = tls.write_all(b"PONG\n").await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    addr
}

fn tls_endpoint(upstream: SocketAddr, ca: &std::path::Path) -> EndpointSource {
    EndpointSource {
        source: "endpoint:fixture-mq".into(),
        name: "fixture-mq".into(),
        protocol: EndpointProtocol::Tls,
        upstream: EndpointUpstream::Tls {
            host: "localhost".into(),
            port: upstream.port(),
        },
        credential: CredentialReference {
            name: "fixture-mq".into(),
        },
        upstream_tls: UpstreamTlsMode::Verify,
        upstream_ca: Some(ca.to_path_buf()),
        auth_header: "authorization".into(),
        read_only: false,
        allowed_operations: Vec::new(),
        allow_dynamic: false,
        budget: EndpointBudget {
            rows_per_hour: 0,
            bytes_per_hour: 0,
        },
        agent: SourceAgentPolicy::granted(),
    }
}

async fn tls_exchange(broker: SocketAddr, preamble: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(broker).await.unwrap();
    stream.write_all(preamble.as_bytes()).await.unwrap();
    stream.write_all(b"PING\n").await.unwrap();
    let mut answer = String::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream.read_to_string(&mut answer),
    )
    .await;
    answer
}

/// The `tls` broker presents the client certificate the credential holds,
/// verifies the server against the configured CA, and relays the stream
/// only for the session's token; a server the CA did not issue is refused.
#[tokio::test(flavor = "multi_thread")]
async fn tls_broker_presents_the_client_certificate_for_the_session_only() {
    let pki = pki();
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, &pki.ca_pem).unwrap();
    let upstream = tls_upstream(&pki).await;
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        tls_endpoint(upstream, &ca),
        Secret::new(pki.client_pem.clone().into_bytes()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    assert!(broker.url().starts_with("tcp://127.0.0.1:"));
    let answer = tls_exchange(broker.local_addr(), &format!("AhSessionToken {TOKEN}\r\n")).await;
    assert_eq!(answer, "PONG\n");
    assert_eq!(gate.first_uses(), 1);
    let answer = tls_exchange(broker.local_addr(), "AhSessionToken another-session\r\n").await;
    assert!(
        answer.starts_with("AH-REFUSED data-auth-required"),
        "{answer}"
    );
    let answer = tls_exchange(broker.local_addr(), "hello\r\n").await;
    assert!(answer.starts_with("AH-REFUSED"), "{answer}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let usage = gate.events().into_iter().find(|e| e.kind == AuditKind::Usage).expect("usage");
    assert!(usage.bytes.unwrap() >= 10);
    let serialized = serde_json::to_string(&gate.events()).unwrap();
    assert!(!serialized.contains("PRIVATE KEY"));

    // A CA that did not issue the server's certificate: refused.
    let other = pki_ca_only();
    let other_ca = dir.path().join("other-ca.pem");
    std::fs::write(&other_ca, other).unwrap();
    let untrusted = EndpointBroker::start(
        tls_endpoint(upstream, &other_ca),
        Secret::new(pki.client_pem.clone().into_bytes()),
        RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied)),
        BrokerOptions::default(),
    )
    .unwrap();
    let answer = tls_exchange(
        untrusted.local_addr(),
        &format!("AhSessionToken {TOKEN}\r\n"),
    )
    .await;
    assert!(
        answer.starts_with("AH-REFUSED upstream-unavailable"),
        "{answer}"
    );
}

fn pki_ca_only() -> String {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name.push(rcgen::DnType::CommonName, "Another CA");
    params.self_signed(&key).unwrap().pem()
}
