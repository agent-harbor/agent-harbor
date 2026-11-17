// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test support (feature `test-hooks` only; never in a production build).
//!
//! - [`ReplayServer`]: a fixture-replay HTTP mock of a SaaS API. It answers
//!   each request from a [`FixtureSet`] of recorded exchanges (method and
//!   exact path-with-query to status, headers and JSON body) and records
//!   every request it receives, so a test asserts on what reached "the API",
//!   not on the handler's own account of it. A request no fixture matches is
//!   answered `404` with a JSON error and recorded too.
//! - [`InterceptingProxy`]: an HTTPS `CONNECT` proxy that terminates TLS with
//!   a leaf certificate for the requested host signed by a per-test
//!   [`TestCa`], then replays fixtures on the decrypted connection. It stands
//!   in for the per-session egress broker (M7c) and is how a test shows that
//!   the client honours `HTTPS_PROXY` and an extra CA bundle: without the CA
//!   the client refuses the certificate, without the proxy the fixture host
//!   (`*.test`, RFC 6761) does not resolve.
//! - The `fixture` connector the binary serves in such builds
//!   ([`FIXTURE_CONNECTOR`]), whose production base is [`FIXTURE_API_BASE`].
//!
//! The servers speak just enough HTTP/1.1 for one request per connection:
//! a request head of at most 64 KiB, a `Content-Length` body of at most
//! 8 MiB (no chunked bodies), and every answer `Connection: close`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::rustls;
use url::Url;

use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name of the test connector.
pub const FIXTURE_CONNECTOR: &str = "fixture";

/// The test connector's "production" API base: a reserved `.test` name
/// (RFC 6761) that resolves nowhere, so it is reachable only through a proxy.
pub const FIXTURE_API_BASE: &str = "https://api.connector-fixture.test";

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// One recorded exchange.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// The request method (`GET`).
    pub method: String,
    /// The exact request target, path and query (`/v1/balance?limit=3`).
    pub path: String,
    /// The response status.
    #[serde(default = "default_status")]
    pub status: u16,
    /// Extra response headers.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// The JSON response body.
    #[serde(default)]
    pub body: Value,
    /// When set, the fixture answers only a request whose body is this JSON
    /// value (compared as parsed JSON, so key order and spacing do not
    /// matter). Two calls of one endpoint that differ only in their body (a
    /// search API's two date ranges) are told apart this way. Absent: any
    /// body matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<Value>,
}

fn default_status() -> u16 {
    200
}

/// The exchanges a fixture server replays.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FixtureSet(pub Vec<Fixture>);

impl FixtureSet {
    /// A set from its JSON form (an array of [`Fixture`] objects), as a
    /// recorded fixture file holds it.
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    fn find(&self, method: &str, path: &str, body: &[u8]) -> Option<&Fixture> {
        let parsed = serde_json::from_slice::<Value>(body).ok();
        self.0.iter().find(|fixture| {
            fixture.method.eq_ignore_ascii_case(method)
                && fixture.path == path
                && fixture
                    .request_body
                    .as_ref()
                    .is_none_or(|expected| parsed.as_ref() == Some(expected))
        })
    }
}

/// One request a fixture server received.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedRequest {
    /// The `CONNECT` target the request was tunnelled to (`host:443`), or
    /// `None` for a direct request.
    pub tunnel: Option<String>,
    /// The request method.
    pub method: String,
    /// The request target.
    pub path: String,
    /// The request headers, names lowercased.
    pub headers: Vec<(String, String)>,
    /// The request body.
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// The first value of header `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

type Log<T> = Arc<Mutex<Vec<T>>>;

fn push<T>(log: &Log<T>, item: T) {
    log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(item);
}

fn snapshot<T: Clone>(log: &Log<T>) -> Vec<T> {
    log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// A request head: the request line's parts and the headers.
struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

/// Read a request head (up to the blank line), returning it and any bytes
/// read past it. `None` at a clean end of input before any byte.
async fn read_head<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> std::io::Result<Option<(Head, Vec<u8>)>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::other("request head too large"));
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return if buffer.is_empty() {
                Ok(None)
            } else {
                Err(std::io::Error::other(
                    "connection closed inside a request head",
                ))
            };
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let rest = buffer.split_off(end + 4);
    let text =
        String::from_utf8(buffer).map_err(|_| std::io::Error::other("non-UTF-8 request head"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(std::io::Error::other(format!(
            "malformed request line `{request_line}`"
        )));
    };
    let headers = lines
        .filter(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    Ok(Some((
        Head {
            method: method.to_string(),
            target: target.to_string(),
            headers,
        },
        rest,
    )))
}

/// Serve one request on `stream` from `fixtures`, recording it.
async fn serve_one<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    mut leftover: Vec<u8>,
    head: Option<Head>,
    tunnel: Option<String>,
    fixtures: &FixtureSet,
    log: &Log<RecordedRequest>,
) -> std::io::Result<()> {
    let head = match head {
        Some(head) => head,
        None => match read_head(&mut stream).await? {
            Some((head, rest)) => {
                leftover = rest;
                head
            }
            None => return Ok(()),
        },
    };
    let lookup = |name: &str| {
        head.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    };
    if lookup("transfer-encoding").is_some() {
        return write_response(
            &mut stream,
            501,
            &[],
            &json!({"error": "chunked bodies are not supported"}),
        )
        .await;
    }
    let length: usize = lookup("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return write_response(&mut stream, 413, &[], &json!({"error": "body too large"})).await;
    }
    let mut body = leftover;
    while body.len() < length {
        let mut chunk = vec![0u8; (length - body.len()).min(64 * 1024)];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(std::io::Error::other(
                "connection closed inside a request body",
            ));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);
    let fixture = fixtures.find(&head.method, &head.target, &body);
    push(
        log,
        RecordedRequest {
            tunnel,
            method: head.method.clone(),
            path: head.target.clone(),
            headers: head.headers.clone(),
            body,
        },
    );
    match fixture {
        Some(fixture) => {
            write_response(&mut stream, fixture.status, &fixture.headers, &fixture.body).await
        }
        None => {
            let error = json!({"error": format!("no fixture for {} {}", head.method, head.target)});
            write_response(&mut stream, 404, &[], &error).await
        }
    }
}

async fn write_response<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: u16,
    headers: &[(String, String)],
    body: &Value,
) -> std::io::Result<()> {
    // A 204 carries no body (RFC 9110 § 15.3.5), so none is written.
    let body = if status == 204 {
        Vec::new()
    } else {
        serde_json::to_vec(body).map_err(std::io::Error::other)?
    };
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        reason(status),
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;
    stream.shutdown().await
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        501 => "Not Implemented",
        _ => "Status",
    }
}

/// A fixture-replay HTTP mock server on a loopback port.
pub struct ReplayServer {
    address: std::net::SocketAddr,
    requests: Log<RecordedRequest>,
    task: JoinHandle<()>,
}

impl ReplayServer {
    /// Listen on `127.0.0.1:0` and replay `fixtures`.
    pub async fn start(fixtures: FixtureSet) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let requests: Log<RecordedRequest> = Arc::default();
        let fixtures = Arc::new(fixtures);
        let log = Arc::clone(&requests);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let fixtures = Arc::clone(&fixtures);
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let _ = serve_one(stream, Vec::new(), None, None, &fixtures, &log).await;
                });
            }
        });
        Ok(Self {
            address,
            requests,
            task,
        })
    }

    /// `http://127.0.0.1:<port>`, for [`ApiBase::test_override`].
    pub fn base_url(&self) -> Url {
        // A loopback socket address always forms a valid URL.
        Url::parse(&format!("http://{}", self.address)).unwrap_or_else(|_| unreachable!())
    }

    /// Every request received so far.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        snapshot(&self.requests)
    }
}

impl Drop for ReplayServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A per-test certificate authority.
pub struct TestCa {
    certificate: rcgen::Certificate,
    key: rcgen::KeyPair,
}

impl TestCa {
    /// A fresh CA.
    pub fn generate() -> Result<Self, rcgen::Error> {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "ah-mcp-connector test CA");
        let key = rcgen::KeyPair::generate()?;
        let certificate = params.self_signed(&key)?;
        Ok(Self { certificate, key })
    }

    /// The CA certificate in PEM, for `SSL_CERT_FILE`.
    pub fn certificate_pem(&self) -> String {
        self.certificate.pem()
    }

    /// A TLS server configuration presenting a leaf for `host` signed by this CA.
    fn server_config(&self, host: &str) -> Result<rustls::ServerConfig, String> {
        let leaf_key = rcgen::KeyPair::generate().map_err(|error| error.to_string())?;
        let mut params = rcgen::CertificateParams::new(vec![host.to_string()])
            .map_err(|error| error.to_string())?;
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let leaf = params
            .signed_by(&leaf_key, &self.certificate, &self.key)
            .map_err(|error| error.to_string())?;
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf_key.serialize_der()),
        );
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key)
        .map_err(|error| error.to_string())
    }
}

/// An HTTPS `CONNECT` proxy that terminates TLS with [`TestCa`] leaves and
/// replays fixtures on the tunnelled requests.
pub struct InterceptingProxy {
    address: std::net::SocketAddr,
    connects: Log<String>,
    requests: Log<RecordedRequest>,
    task: JoinHandle<()>,
}

impl InterceptingProxy {
    /// Listen on `127.0.0.1:0`.
    pub async fn start(ca: TestCa, fixtures: FixtureSet) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let connects: Log<String> = Arc::default();
        let requests: Log<RecordedRequest> = Arc::default();
        let state = Arc::new((ca, fixtures, Arc::clone(&connects), Arc::clone(&requests)));
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let (ca, fixtures, connects, requests) = &*state;
                    let _ = proxy_connection(stream, ca, fixtures, connects, requests).await;
                });
            }
        });
        Ok(Self {
            address,
            connects,
            requests,
            task,
        })
    }

    /// `http://127.0.0.1:<port>`, for `HTTPS_PROXY`.
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Every `CONNECT` target received, in order (`host:port`).
    pub fn connects(&self) -> Vec<String> {
        snapshot(&self.connects)
    }

    /// Every request received inside a tunnel whose TLS handshake succeeded.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        snapshot(&self.requests)
    }
}

impl Drop for InterceptingProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn proxy_connection(
    mut stream: TcpStream,
    ca: &TestCa,
    fixtures: &FixtureSet,
    connects: &Log<String>,
    requests: &Log<RecordedRequest>,
) -> std::io::Result<()> {
    let Some((head, _)) = read_head(&mut stream).await? else {
        return Ok(());
    };
    if head.method != "CONNECT" {
        return write_response(
            &mut stream,
            405,
            &[],
            &json!({"error": "only CONNECT is proxied"}),
        )
        .await;
    }
    push(connects, head.target.clone());
    let host = head
        .target
        .rsplit_once(':')
        .map_or(head.target.as_str(), |(host, _)| host)
        .to_string();
    stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    stream.flush().await?;
    let config = ca.server_config(&host).map_err(std::io::Error::other)?;
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(config)).accept(stream).await?;
    serve_one(tls, Vec::new(), None, Some(head.target), fixtures, requests).await
}

/// The `fixture` connector: four tools exercising the framework's paths.
///
/// - `fixture.echo` returns its arguments and the access mode.
/// - `fixture.http_get` GETs `path` under [`FIXTURE_API_BASE`] with a bearer
///   token and returns the status and JSON body; a transport failure is a
///   tool error carrying the reason.
/// - `fixture.fail` always fails as a tool error with details.
/// - `fixture.strict` needs an integer `count`, else invalid arguments.
pub struct FixtureConnector {
    mode: AccessMode,
    http: SaasHttpClient,
}

/// The bearer token `fixture.http_get` sends, so a test can see the header
/// arrive where a broker would substitute a placeholder.
pub const FIXTURE_BEARER: &str = "fixture-placeholder-token";

/// The registry constructor of [`FixtureConnector`].
pub fn build_fixture_connector(
    context: &ConnectorContext,
) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(FIXTURE_API_BASE)?, &context.http)?;
    Ok(Arc::new(FixtureConnector {
        mode: context.mode,
        http,
    }))
}

impl FixtureConnector {
    /// A fixture connector over an explicit client (an in-process test may
    /// point it at a [`ReplayServer`] through [`ApiBase::test_override`]).
    pub fn new(mode: AccessMode, http: SaasHttpClient) -> Self {
        Self { mode, http }
    }
}

#[async_trait]
impl ConnectorHandler for FixtureConnector {
    fn connector(&self) -> &str {
        FIXTURE_CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "fixture.echo".into(),
                description: "Return the arguments.".into(),
                input_schema: json!({"type": "object"}),
            },
            ToolDefinition {
                name: "fixture.http_get".into(),
                description: "GET a path of the fixture API.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "fixture.fail".into(),
                description: "Always fail.".into(),
                input_schema: json!({"type": "object", "additionalProperties": false}),
            },
            ToolDefinition {
                name: "fixture.strict".into(),
                description: "Needs an integer count.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {"count": {"type": "integer"}},
                    "required": ["count"]
                }),
            },
        ]
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        match call.name.as_str() {
            "fixture.echo" => Ok(ToolOutput::new(json!({
                "mode": self.mode.as_str(),
                "arguments": call.arguments,
            }))),
            "fixture.http_get" => {
                let Some(path) = call.arguments.get("path").and_then(Value::as_str) else {
                    return Err(ToolError::InvalidArguments(
                        "`path` must be a string".into(),
                    ));
                };
                let request = self
                    .http
                    .request(Method::GET, path)
                    .map_err(|error| ToolError::InvalidArguments(error.to_string()))?
                    .bearer_auth(FIXTURE_BEARER);
                let response =
                    self.http.send_json(request).await.map_err(|error| ToolError::Failed {
                        message: error.to_string(),
                        details: None,
                    })?;
                Ok(ToolOutput::new(
                    json!({"status": response.status, "body": response.body}),
                ))
            }
            "fixture.fail" => Err(ToolError::Failed {
                message: "the fixture API refused the call".into(),
                details: Some(json!({"status": 402})),
            }),
            "fixture.strict" => match call.arguments.get("count") {
                Some(count) if count.is_i64() || count.is_u64() => {
                    Ok(ToolOutput::new(json!({"count": count})))
                }
                _ => Err(ToolError::InvalidArguments(
                    "`count` must be an integer".into(),
                )),
            },
            other => Err(ToolError::failed(format!("no such fixture tool {other}"))),
        }
    }
}
