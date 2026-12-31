// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7c**: the SaaS connector egress broker
//! (`llm_api_proxy::connector_broker`), run for real in front of loopback
//! HTTPS servers.
//!
//! Every test starts the real broker on a loopback port with a real
//! per-session CA, and drives it with a real HTTP client given only what a
//! connector's process is given: the broker as its HTTPS proxy, the
//! per-session CA as its only trust root, and the `ah_broker_ref:` placeholder.
//! The bindings are a real `ConnectorRelay` with a static key registered
//! directly, as the broker's caller supplies them.
//!
//! # What is a stand-in, and why
//!
//! - **The SaaS APIs** are loopback TLS servers ([`MockSaas`]) that record every
//!   TCP connection and every request they decode, and answer a fixed response.
//!   A real SaaS account would put a real credential on the network and make the
//!   test depend on a third party; what is under test is what the broker sends,
//!   and the recording server is the oracle for exactly that. Its echo routes
//!   reflect the request's `Authorization` header into an error body
//!   or a response header, in a chosen encoding, or into a chunked body split
//!   inside the secret: what a real API's error page may do, made certain, so
//!   what the broker hands back to the client can be checked against it. No
//!   real API reflects a credential on demand, which is why a stand-in is
//!   needed for this half at all.
//! - **Their certificates** come from a test root generated per test, which the
//!   broker is told to trust *instead of* the platform store
//!   (`BrokerUpstream::with_roots_pem`). Production trusts the platform store;
//!   a fixture cannot get a certificate for `api.saas-a.test` into it. The
//!   per-session CA is never one of these roots, and one test asserts the
//!   broker refuses to start if it is.
//! - **Name resolution**: the broker dials `https://<host>/…` with no port
//!   (port 443 only); `BrokerUpstream::route` maps `<host>:443` to the mock's
//!   loopback port. Only the address lookup is replaced: the URL, the port rule
//!   and the certificate's name check are the production ones. Binding port 443
//!   would need privileges a test does not have.
//! - **The client** is `reqwest` with the broker set as its HTTPS proxy
//!   explicitly rather than through the `HTTPS_PROXY` variable, because tests in
//!   one process share their environment; the request it sends through the
//!   proxy (`CONNECT host:443`, then TLS with the host as SNI) is the one the
//!   variable produces. The CONNECT-refusal test speaks raw HTTP/1.1 instead, to
//!   read the broker's exact answer.
//! - **The token service** refuses every refresh: these bindings are static
//!   keys, so a refresh would be a defect (`NoRefresh`).
//! - **The proxy secret** (M7d): the client is given the broker's proxy URL,
//!   which carries the session's proxy secret as its password, exactly what a
//!   connector's `HTTPS_PROXY` holds; the hand-written requests carry the
//!   `Proxy-Authorization` header a client derives from it
//!   (`Fixture::proxy_authorization`).
//!
//! Not covered here: the OAuth refresh-and-reseal test
//! (`the_broker_refreshes_an_expired_oauth_token_and_reseals_it`), which needs
//! the vault binding load of `ah-cli`'s `broker_bridge` and so lives in
//! `crates/ah-cli/tests/connector_broker_vault.rs`.

#![cfg(unix)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_credential_broker::destination::ConnectorEgressPolicy;
use ah_credential_broker::relay::{
    ConnectorRelay, OAuthTokenService, PersistError, PersistRequest, RefreshRequest,
    RefreshedTokens, TokenRefreshError,
};
use llm_api_proxy::connector_broker::{
    BrokerUpstream, ConnectorBrokerConfig, ConnectorEgressBroker, PROXY_USERNAME, ProxySecret,
    REFUSAL_HEADER, RelayHandle,
};
use llm_api_proxy::mitm::{GeneratedCa, generate_ca, issue_server_certificate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// The sealed secret. Distinctive, so any appearance of it is unambiguous.
const SECRET: &str = "sk_live_M7C_SECRET_0123456789abcdef";
const SERVICE: &str = "saas-a";
const CREDENTIAL: &str = "api-key";
const API_HOST: &str = "api.saas-a.test";
/// Allowlisted for the same binding: a redirect to it must still be withheld.
const SIBLING_HOST: &str = "files.saas-a.test";
/// Allowlisted, but serving a certificate from a root the broker does not trust.
const UNTRUSTED_HOST: &str = "eu.saas-a.test";
/// Allowlisted, but serving a certificate signed by the per-session CA.
const SESSION_SIGNED_HOST: &str = "us.saas-a.test";
/// No binding allows it.
const UNRELATED_HOST: &str = "api.unrelated.test";

fn placeholder() -> String {
    format!("ah_broker_ref:{SERVICE}:{CREDENTIAL}")
}

/// A token service for static bindings: any call is a defect.
struct NoRefresh;

impl OAuthTokenService for NoRefresh {
    fn refresh(&self, _: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError> {
        Err(TokenRefreshError::Transport)
    }

    fn persist(&self, _: &PersistRequest<'_>) -> Result<(), PersistError> {
        Err(PersistError)
    }
}

/// One request a mock decoded.
#[derive(Clone, Debug)]
struct Recorded {
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn contains_secret(&self) -> bool {
        self.headers.iter().any(|(n, v)| n.contains(SECRET) || v.contains(SECRET))
            || self.target.contains(SECRET)
            || String::from_utf8_lossy(&self.body).contains(SECRET)
    }
}

#[derive(Default)]
struct Log {
    connections: usize,
    requests: Vec<Recorded>,
}

/// A loopback HTTPS server presenting a leaf for `host` signed by `ca`.
/// Answers `/redirect-*` with a 302 and everything else with 200.
struct MockSaas {
    addr: SocketAddr,
    log: Arc<Mutex<Log>>,
}

impl MockSaas {
    async fn start(host: &str, ca: &GeneratedCa) -> Self {
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &[host.to_string()])
            .expect("issue the mock's certificate");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(ca.cert_der.clone()),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("mock TLS config");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("mock addr");
        let log = Arc::new(Mutex::new(Log::default()));
        let recorder = Arc::clone(&log);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                recorder.lock().unwrap().connections += 1;
                let acceptor = acceptor.clone();
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    // A handshake the broker aborts (an untrusted certificate)
                    // ends here, with nothing decoded.
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(request) = read_request(&mut tls).await else {
                        return;
                    };
                    let pieces = respond(&request);
                    recorder.lock().unwrap().requests.push(request);
                    // Each piece is written and flushed on its own, with a
                    // pause between them, so a body split into pieces reaches
                    // the broker as separate reads (separate HTTP chunks).
                    for (index, piece) in pieces.iter().enumerate() {
                        if index > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                        if tls.write_all(piece).await.is_err() || tls.flush().await.is_err() {
                            return;
                        }
                    }
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { addr, log }
    }

    fn connections(&self) -> usize {
        self.log.lock().unwrap().connections
    }

    fn requests(&self) -> Vec<Recorded> {
        self.log.lock().unwrap().requests.clone()
    }
}

/// The mock's answer to `request`, as the byte pieces it is written in.
///
/// `/redirect-*` answer a 302 and everything else a 200, except the echo
/// routes, which stand for an upstream that reflects the request's
/// `Authorization` header back: `/echo-body?enc=<e>` puts it in an
/// error body, `/echo-header?enc=<e>` in a response header, both encoded as
/// [`encode_echo`] names; `/echo-chunked` sends it raw in a chunked body
/// split in the middle of the secret, in two pieces; `/echo-br` answers a
/// body under a content coding the broker cannot read.
fn respond(request: &Recorded) -> Vec<Vec<u8>> {
    let (path, query) = request.target.split_once('?').unwrap_or((request.target.as_str(), ""));
    let encoding = query.strip_prefix("enc=").unwrap_or("raw");
    let reflected = request.header("authorization").unwrap_or_default().to_string();
    let (status, location, extra_header, body) = match path {
        "/redirect-sibling" => (
            "302 Found",
            Some(format!("https://{SIBLING_HOST}/v1/x")),
            None,
            None,
        ),
        "/redirect-unrelated" => (
            "302 Found",
            Some(format!("https://{UNRELATED_HOST}/")),
            None,
            None,
        ),
        "/redirect-protocol-relative" => (
            "302 Found",
            Some(format!("//{SIBLING_HOST}/v1/x")),
            None,
            None,
        ),
        "/redirect-relative" => ("302 Found", Some("/v1/next".to_string()), None, None),
        "/redirect-other-port" => (
            "302 Found",
            Some(format!("https://{API_HOST}:8443/v1/x")),
            None,
            None,
        ),
        "/echo-body" => (
            "401 Unauthorized",
            None,
            None,
            Some(format!(
                "{{\"error\":\"invalid credential\",\"received\":\"{}\"}}",
                encode_echo(encoding, reflected.as_bytes())
            )),
        ),
        "/echo-header" => (
            "401 Unauthorized",
            None,
            Some(format!(
                "x-received-authorization: {}\r\n",
                encode_echo(encoding, reflected.as_bytes())
            )),
            None,
        ),
        "/echo-chunked" => {
            let body = format!("{{\"error\":\"invalid credential\",\"received\":\"{reflected}\"}}");
            // Split inside the secret itself: neither piece holds it whole.
            let at = body.find(SECRET).expect("the reflected header carries the secret")
                + SECRET.len() / 2;
            let chunk = |text: &str| format!("{:x}\r\n{text}\r\n", text.len()).into_bytes();
            let head = "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\n\
                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            let mut first = head.as_bytes().to_vec();
            first.extend(chunk(&body[..at]));
            let mut second = chunk(&body[at..]);
            second.extend_from_slice(b"0\r\n\r\n");
            return vec![first, second];
        }
        "/echo-br" => (
            "200 OK",
            None,
            Some("content-encoding: br\r\n".to_string()),
            Some("not-really-brotli".to_string()),
        ),
        _ => ("200 OK", None, None, None),
    };
    let body = body.unwrap_or_else(|| "{\"ok\":true}".to_string());
    let location = location.map(|l| format!("location: {l}\r\n")).unwrap_or_default();
    let extra_header = extra_header.unwrap_or_default();
    vec![
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{location}{extra_header}\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    ]
}

/// `bytes` in the encoding a reflecting upstream might use: `raw`, `base64`
/// (RFC 4648 §4), `base64url` (§5, unpadded), `hex`, `hex-upper`, `percent`
/// (every byte as `%XX`, RFC 3986 §2.1) or `json-unicode` (every byte as a
/// JSON `\u00XX` escape, RFC 8259 §7).
fn encode_echo(encoding: &str, bytes: &[u8]) -> String {
    use base64::Engine as _;
    match encoding {
        "raw" => String::from_utf8_lossy(bytes).to_string(),
        "base64" => base64::engine::general_purpose::STANDARD.encode(bytes),
        "base64url" => base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        "hex" => hex::encode(bytes),
        "hex-upper" => hex::encode_upper(bytes),
        "percent" => bytes.iter().map(|b| format!("%{b:02X}")).collect(),
        "json-unicode" => bytes.iter().map(|b| format!("\\u{b:04x}")).collect(),
        other => panic!("unknown echo encoding {other}"),
    }
}

/// Every encoding [`encode_echo`] knows: the set the broker's response check
/// must catch.
const ECHO_ENCODINGS: [&str; 7] = [
    "raw",
    "base64",
    "base64url",
    "hex",
    "hex-upper",
    "percent",
    "json-unicode",
];

/// Read one HTTP/1.1 request (`content-length` bodies only: the broker always
/// sends one).
async fn read_request<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> Option<Recorded> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).to_string();
    let mut lines = head.split("\r\n");
    let target = lines.next()?.split_whitespace().nth(1)?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buffer[end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some(Recorded {
        target,
        headers,
        body,
    })
}

/// The broker, its mocks and the client.
struct Fixture {
    session_ca: GeneratedCa,
    api: MockSaas,
    sibling: MockSaas,
    untrusted: MockSaas,
    session_signed: MockSaas,
    unrelated: MockSaas,
    proxy: String,
    proxy_addr: SocketAddr,
    proxy_secret: ProxySecret,
    relay: RelayHandle,
}

impl Fixture {
    async fn start() -> Self {
        let test_root = generate_ca("M7c test root").expect("test root");
        let other_root = generate_ca("M7c root the broker does not trust").expect("other root");
        let session_ca = generate_ca("M7c per-session CA").expect("session CA");

        let api = MockSaas::start(API_HOST, &test_root).await;
        let sibling = MockSaas::start(SIBLING_HOST, &test_root).await;
        let untrusted = MockSaas::start(UNTRUSTED_HOST, &other_root).await;
        let session_signed = MockSaas::start(SESSION_SIGNED_HOST, &session_ca).await;
        // Trusted and routed: only the tunnel gate keeps the broker from it.
        let unrelated = MockSaas::start(UNRELATED_HOST, &test_root).await;

        let mut relay = ConnectorRelay::new();
        let hosts: Vec<String> = [API_HOST, SIBLING_HOST, UNTRUSTED_HOST, SESSION_SIGNED_HOST]
            .iter()
            .map(|h| h.to_string())
            .collect();
        relay
            .register_static(
                CREDENTIAL,
                ConnectorEgressPolicy::new(SERVICE, &hosts, &[]).expect("policy"),
                SECRET.to_string(),
            )
            .expect("bind the static key");

        let upstream = BrokerUpstream::with_roots_pem(test_root.cert_pem.clone())
            .route(API_HOST, api.addr)
            .route(SIBLING_HOST, sibling.addr)
            .route(UNTRUSTED_HOST, untrusted.addr)
            .route(SESSION_SIGNED_HOST, session_signed.addr)
            .route(UNRELATED_HOST, unrelated.addr);
        let proxy_secret = ProxySecret::generate();
        let broker = ConnectorEgressBroker::bind(
            ConnectorBrokerConfig {
                listen_addr: "127.0.0.1:0".parse().unwrap(),
                session_ca: session_ca.clone(),
                upstream,
                proxy_secret: proxy_secret.clone(),
            },
            relay,
            NoRefresh,
        )
        .await
        .expect("bind the broker");
        let proxy = broker.proxy_url().expect("proxy url");
        let proxy_addr = broker.local_addr().expect("broker addr");
        let relay = broker.relay();
        tokio::spawn(broker.run());
        Self {
            session_ca,
            api,
            sibling,
            untrusted,
            session_signed,
            unrelated,
            proxy,
            proxy_addr,
            proxy_secret,
            relay,
        }
    }

    /// The `Proxy-Authorization` header a client derives from the proxy URL
    /// (`Basic`, RFC 7617), as one request line.
    fn proxy_authorization(&self) -> String {
        basic_proxy_authorization(PROXY_USERNAME, self.proxy_secret.expose())
    }

    /// `request` (a raw proxy request ending in a blank line) with this
    /// session's `Proxy-Authorization` header after its request line.
    fn authorized(&self, request: &str) -> String {
        let (line, rest) = request.split_once("\r\n").expect("a request line");
        format!("{line}\r\n{}{rest}", self.proxy_authorization())
    }

    /// A client that knows only the proxy, the per-session CA and the
    /// placeholder, and follows no redirect on its own.
    fn client(&self) -> reqwest::Client {
        reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(self.session_ca.cert_pem.as_bytes())
                    .expect("session CA"),
            )
            .proxy(reqwest::Proxy::https(self.proxy.as_str()).expect("proxy"))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client")
    }

    async fn lends(&self) -> usize {
        self.relay.counts().await.expect("relay counts").lends
    }
}

fn refusal_of(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(REFUSAL_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_connector_broker_releases_the_secret_only_to_an_allowlisted_host_over_tls() {
    let fx = Fixture::start().await;
    let client = fx.client();

    let response = client
        .get(format!("https://{API_HOST}/v1/charges?limit=1"))
        .header("authorization", format!("Bearer {}", placeholder()))
        .send()
        .await
        .expect("the allowlisted request goes through the broker");
    assert_eq!(response.status(), 200);
    let body = response.text().await.expect("body");
    assert_eq!(body, "{\"ok\":true}");
    assert!(!body.contains(SECRET));

    let received = fx.api.requests();
    assert_eq!(received.len(), 1, "the allowlisted host saw one request");
    assert_eq!(
        received[0].header("authorization"),
        Some(format!("Bearer {SECRET}").as_str()),
        "the allowlisted host received exactly the sealed secret, not the placeholder"
    );
    assert_eq!(received[0].target, "/v1/charges?limit=1");
    assert_eq!(received[0].header("host"), Some(API_HOST));

    let refused = client
        .get(format!("https://{UNRELATED_HOST}/v1/charges"))
        .header("authorization", format!("Bearer {}", placeholder()))
        .send()
        .await;
    assert!(
        refused.is_err(),
        "the broker refuses the tunnel to a host no binding allows"
    );
    assert_eq!(
        fx.unrelated.connections(),
        0,
        "the unlisted host saw no connection"
    );
    assert_eq!(fx.lends().await, 1, "the secret was read exactly once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_placeholder_outside_header_values_is_refused_by_the_running_broker() {
    let fx = Fixture::start().await;
    let client = fx.client();
    let bearer = format!("Bearer {}", placeholder());
    let url = format!("https://{API_HOST}/v1/charges");

    let cases: Vec<(&str, reqwest::RequestBuilder, &str)> = vec![
        (
            "placeholder in the request target",
            client
                .get(format!("{url}?key={}", placeholder()))
                .header("authorization", &bearer),
            "broker_ref_outside_header_values",
        ),
        (
            // `ah_broker_ref:saas-a:api-key` written as a header line: the
            // field name ends at the first colon.
            "placeholder in a header name",
            client.get(&url).header("ah_broker_ref", format!("{SERVICE}:{CREDENTIAL}")),
            "broker_ref_outside_header_values",
        ),
        (
            "placeholder in the body",
            client
                .post(&url)
                .header("authorization", &bearer)
                .body(format!("{{\"token\":\"{}\"}}", placeholder())),
            "broker_ref_outside_header_values",
        ),
        (
            "SNI and Host name different allowlisted hosts",
            client.get(&url).header("host", SIBLING_HOST).header("authorization", &bearer),
            "connector_sni_host_mismatch",
        ),
        (
            "trailing-dot Host",
            client
                .get(&url)
                .header("host", format!("{API_HOST}."))
                .header("authorization", &bearer),
            "connector_trailing_dot",
        ),
    ];
    for (what, request, code) in cases {
        let response = request.send().await.unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(response.status(), 403, "{what}");
        assert_eq!(refusal_of(&response), code, "{what}");
        let body = response.text().await.expect("body");
        assert!(
            !body.contains(SECRET) && !body.contains("ah_broker_ref"),
            "{what}: {body}"
        );
    }
    assert!(
        fx.api.requests().is_empty(),
        "the SaaS host recorded no request"
    );
    assert!(fx.sibling.requests().is_empty(), "nor did the sibling host");
    assert_eq!(fx.lends().await, 0, "no refusal read the secret");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_broker_does_not_carry_the_credential_through_an_off_host_redirect() {
    let fx = Fixture::start().await;
    let client = fx.client();
    let bearer = format!("Bearer {}", placeholder());

    // The worst client: it follows any redirect it is given, re-sending its
    // Authorization header (placeholder included) to wherever it points.
    let fetch = |path: &str| {
        let client = client.clone();
        let bearer = bearer.clone();
        let path = path.to_string();
        async move {
            let first = client
                .get(format!("https://{API_HOST}{path}"))
                .header("authorization", &bearer)
                .send()
                .await
                .expect("first hop");
            let followed = match first.headers().get("location").and_then(|l| l.to_str().ok()) {
                Some(location) if first.status().is_redirection() => {
                    let next = if location.starts_with('/') && !location.starts_with("//") {
                        format!("https://{API_HOST}{location}")
                    } else if let Some(rest) = location.strip_prefix("//") {
                        format!("https://{rest}")
                    } else {
                        location.to_string()
                    };
                    Some(client.get(next).header("authorization", &bearer).send().await)
                }
                _ => None,
            };
            (
                first.status(),
                refusal_of(&first),
                first.headers().contains_key("location"),
                followed,
            )
        }
    };

    for (path, refusal) in [
        ("/redirect-sibling", "connector_redirect_leaves_destination"),
        (
            "/redirect-protocol-relative",
            "connector_redirect_leaves_destination",
        ),
        (
            "/redirect-unrelated",
            "connector_redirect_leaves_destination",
        ),
        // The same host on another port is another destination (rule 2).
        ("/redirect-other-port", "connector_non_default_port"),
    ] {
        let (status, code, has_location, followed) = fetch(path).await;
        assert_eq!(status, 502, "{path}: the off-host redirect is withheld");
        assert_eq!(code, refusal, "{path}");
        assert!(!has_location, "{path}: the client is not given a Location");
        assert!(followed.is_none(), "{path}: nothing to follow");
    }
    assert!(
        fx.sibling.requests().iter().all(|r| !r.contains_secret()),
        "the sibling host never received the secret"
    );
    assert!(fx.sibling.requests().is_empty(), "nor any request");
    assert_eq!(
        fx.unrelated.connections(),
        0,
        "the unrelated host saw no connection"
    );

    // Positive control: a same-host redirect reaches the client and may be
    // followed, so the refusals above are not "every redirect is withheld".
    let (status, code, has_location, followed) = fetch("/redirect-relative").await;
    assert_eq!(status, 302);
    assert!(code.is_empty());
    assert!(has_location);
    let followed = followed.expect("followed").expect("same-host hop");
    assert_eq!(followed.status(), 200);
    let api = fx.api.requests();
    assert!(api.iter().any(|r| r.target == "/v1/next"
        && r.header("authorization") == Some(format!("Bearer {SECRET}").as_str())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_broker_verifies_the_upstream_certificate() {
    let fx = Fixture::start().await;
    let client = fx.client();
    let bearer = format!("Bearer {}", placeholder());

    for (host, mock) in [
        (UNTRUSTED_HOST, &fx.untrusted),
        (SESSION_SIGNED_HOST, &fx.session_signed),
    ] {
        let response = client
            .get(format!("https://{host}/v1/charges"))
            .header("authorization", &bearer)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{host}: {e}"));
        assert_eq!(
            response.status(),
            502,
            "{host}: an untrusted upstream is refused"
        );
        assert_eq!(
            refusal_of(&response),
            "connector_broker_upstream_failed",
            "{host}"
        );
        assert!(
            mock.connections() >= 1,
            "{host}: the broker did dial it (the route is real)"
        );
        assert!(
            mock.requests().is_empty(),
            "{host}: no request was ever sent on that connection"
        );
    }

    // Positive control: the same client and binding reach a host whose
    // certificate the broker's roots do trust.
    let ok = client
        .get(format!("https://{API_HOST}/v1/charges"))
        .header("authorization", &bearer)
        .send()
        .await
        .expect("trusted host");
    assert_eq!(ok.status(), 200);

    // The per-session CA is refused as an upstream root outright.
    let mut relay = ConnectorRelay::new();
    relay
        .register_static(
            CREDENTIAL,
            ConnectorEgressPolicy::new(SERVICE, &[API_HOST.to_string()], &[]).unwrap(),
            SECRET.to_string(),
        )
        .unwrap();
    let refused = ConnectorEgressBroker::bind(
        ConnectorBrokerConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            session_ca: fx.session_ca.clone(),
            upstream: BrokerUpstream::with_roots_pem(fx.session_ca.cert_pem.clone()),
            proxy_secret: ProxySecret::generate(),
        },
        relay,
        NoRefresh,
    )
    .await;
    assert!(
        refused.is_err(),
        "a broker trusting its own CA upstream does not start"
    );
}

/// `Proxy-Authorization: Basic base64(user:password)`, CRLF-terminated.
fn basic_proxy_authorization(user: &str, password: &str) -> String {
    use base64::Engine as _;
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// Send `request` raw to the broker and return its status line and refusal id.
async fn raw_proxy_request(proxy: SocketAddr, request: &str) -> (String, String) {
    let mut stream = TcpStream::connect(proxy).await.expect("connect to the broker");
    stream.write_all(request.as_bytes()).await.expect("send");
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    let answer = String::from_utf8_lossy(&answer).to_string();
    let status = answer.lines().next().unwrap_or_default().to_string();
    let code = answer
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{REFUSAL_HEADER}: ")))
        .unwrap_or_default()
        .to_string();
    (status, code)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_to_a_host_no_connector_allows_is_refused() {
    let fx = Fixture::start().await;
    let unrelated_port = fx.unrelated.addr.port();

    let cases = [
        (
            format!("CONNECT {UNRELATED_HOST}:443 HTTP/1.1\r\nHost: {UNRELATED_HOST}:443\r\n\r\n"),
            "connector_broker_connect_host_not_allowed",
        ),
        (
            // The unrelated mock's own address: a broker that tunnelled would
            // reach it directly.
            format!(
                "CONNECT 127.0.0.1:{unrelated_port} HTTP/1.1\r\nHost: 127.0.0.1:{unrelated_port}\r\n\r\n"
            ),
            "connector_broker_connect_host_not_allowed",
        ),
        (
            format!("CONNECT {API_HOST}:8443 HTTP/1.1\r\nHost: {API_HOST}:8443\r\n\r\n"),
            "connector_broker_connect_port_not_443",
        ),
        (
            format!("GET http://{API_HOST}/v1/charges HTTP/1.1\r\nHost: {API_HOST}\r\n\r\n"),
            "connector_broker_connect_required",
        ),
    ];
    for (request, code) in &cases {
        let (status, refused) = raw_proxy_request(fx.proxy_addr, &fx.authorized(request)).await;
        assert!(status.starts_with("HTTP/1.1 403"), "{request:?}: {status}");
        assert_eq!(refused, *code, "{request:?}");
    }

    // And through a real client: the tunnel is refused, not opened.
    let refused = fx.client().get(format!("https://{UNRELATED_HOST}/")).send().await;
    assert!(refused.is_err());

    assert_eq!(
        fx.unrelated.connections(),
        0,
        "the unlisted target saw no connection"
    );
    assert_eq!(
        fx.api.connections(),
        0,
        "nor did the allowlisted host on another port"
    );
    assert_eq!(fx.lends().await, 0);
}

/// A TLS tunnel through the broker opened by hand: `CONNECT connect_host:443`,
/// then a handshake naming `sni`, trusting only the per-session CA. The
/// broker's leaf names every allowed host, so any allowed `sni` handshakes;
/// what the tunnel then carries is the broker's lock to decide.
async fn open_tunnel(
    fx: &Fixture,
    connect_host: &str,
    sni: &str,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    use tokio_rustls::rustls::{ClientConfig, RootCertStore};
    let mut stream = TcpStream::connect(fx.proxy_addr).await.expect("connect to the broker");
    stream
        .write_all(
            fx.authorized(&format!(
                "CONNECT {connect_host}:443 HTTP/1.1\r\nHost: {connect_host}:443\r\n\r\n"
            ))
            .as_bytes(),
        )
        .await
        .expect("send CONNECT");
    // Byte by byte, so nothing of the TLS that follows is consumed here.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await.expect("read the CONNECT answer");
        head.push(byte[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "CONNECT {connect_host}: {}",
        String::from_utf8_lossy(&head)
    );
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(fx.session_ca.cert_der.clone()))
        .expect("trust the session CA");
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(sni.to_string())
        .expect("server name");
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .expect("handshake with the broker")
}

/// Read one answer from the broker: its status code, refusal id and body.
async fn read_answer<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> (u16, String, String) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await.expect("read the answer head");
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status code");
    let header = |name: &str| {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(n, _)| n.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
    };
    let length: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0_u8; length];
    stream.read_exact(&mut body).await.expect("read the answer body");
    (
        status,
        header(REFUSAL_HEADER).unwrap_or_default(),
        String::from_utf8_lossy(&body).to_string(),
    )
}

/// The tunnel's own lock, driven by a hand-written client that does what a
/// compliant one never would: every request inside a tunnel opened to the API
/// host must name that host (SNI, the one `Host`, an absolute-form target),
/// placeholder or not, and on every request of a kept-alive connection, not
/// only the first. Each refused attempt aims at the sibling host, which the
/// same binding allows, so only the tunnel lock (not the relay's allowlist)
/// stands between it and the credential. Framing is the broker's own: a
/// chunked request reaches the upstream with a `Content-Length` and no
/// `Transfer-Encoding`, so nothing the client frames reaches the upstream's
/// parser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tunnel_carries_requests_to_its_connect_host_only() {
    let fx = Fixture::start().await;
    let bearer = format!("Bearer {}", placeholder());

    let attempts = [
        (
            "SNI and Host both name the sibling inside a tunnel to the API host",
            SIBLING_HOST,
            format!(
                "GET /v1/x HTTP/1.1\r\nHost: {SIBLING_HOST}\r\nAuthorization: {bearer}\r\n\r\n"
            ),
            "connector_host_not_allowlisted",
        ),
        (
            "the same, carrying no placeholder",
            SIBLING_HOST,
            format!("GET /v1/x HTTP/1.1\r\nHost: {SIBLING_HOST}\r\n\r\n"),
            "connector_host_not_allowlisted",
        ),
        (
            "two Host headers",
            API_HOST,
            format!(
                "GET /v1/x HTTP/1.1\r\nHost: {API_HOST}\r\nHost: {SIBLING_HOST}\r\n\
                 Authorization: {bearer}\r\n\r\n"
            ),
            "connector_duplicate_host_header",
        ),
        (
            "an absolute-form target naming the sibling",
            API_HOST,
            format!(
                "GET https://{SIBLING_HOST}/v1/x HTTP/1.1\r\nHost: {API_HOST}\r\n\
                 Authorization: {bearer}\r\n\r\n"
            ),
            "connector_target_host_mismatch",
        ),
        (
            "a Host naming the API host on another port",
            API_HOST,
            format!(
                "GET /v1/x HTTP/1.1\r\nHost: {API_HOST}:8443\r\nAuthorization: {bearer}\r\n\r\n"
            ),
            "connector_non_default_port",
        ),
    ];
    for (what, sni, request, code) in &attempts {
        let mut tls = open_tunnel(&fx, API_HOST, sni).await;
        tls.write_all(request.as_bytes()).await.expect("send");
        let (status, refused, body) = read_answer(&mut tls).await;
        assert_eq!(status, 403, "{what}");
        assert_eq!(refused, *code, "{what}");
        assert!(!body.contains(SECRET), "{what}: {body}");
    }
    assert!(
        fx.sibling.requests().is_empty(),
        "the sibling host saw no request"
    );
    assert!(fx.api.requests().is_empty(), "nor did the API host");
    assert_eq!(fx.lends().await, 0, "no attempt read the secret");

    // A kept-alive tunnel: the first request is admitted (chunked, so the
    // broker re-frames it), the second re-targets the tunnel and is refused.
    let mut tls = open_tunnel(&fx, API_HOST, API_HOST).await;
    tls.write_all(
        format!(
            "POST /v1/charges HTTP/1.1\r\nHost: {API_HOST}\r\nAuthorization: {bearer}\r\n\
             Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .expect("send the first request");
    let (status, refused, _) = read_answer(&mut tls).await;
    assert_eq!(status, 200, "the first request is admitted");
    assert!(refused.is_empty());
    tls.write_all(
        format!("GET /v1/x HTTP/1.1\r\nHost: {SIBLING_HOST}\r\nAuthorization: {bearer}\r\n\r\n")
            .as_bytes(),
    )
    .await
    .expect("send the second request");
    let (status, refused, _) = read_answer(&mut tls).await;
    assert_eq!(
        status, 403,
        "the second request may not re-target the tunnel"
    );
    assert_eq!(refused, "connector_sni_host_mismatch");

    let received = fx.api.requests();
    assert_eq!(received.len(), 1, "only the admitted request went upstream");
    assert_eq!(
        received[0].header("authorization"),
        Some(format!("Bearer {SECRET}").as_str())
    );
    assert_eq!(received[0].body, b"hello", "the de-chunked body");
    assert_eq!(received[0].header("content-length"), Some("5"));
    assert_eq!(received[0].header("transfer-encoding"), None);
    assert!(
        fx.sibling.requests().is_empty(),
        "the sibling host saw no request"
    );
    assert_eq!(fx.lends().await, 1);
}

/// Department SaaS Connectors M7d (the M7c open item "who may reach the
/// listener"): the broker's loopback listener answers only a connection whose
/// first request carries the session's proxy secret. Without it (no header, a
/// wrong password, the right password under another scheme, malformed Basic,
/// or the header twice) the broker answers `407` with its refusal id and a
/// `Basic` challenge, before it even looks at the target, so an unlisted
/// host gets the same answer as an allowed one; nothing is dialled and
/// nothing is lent. With the secret the same `CONNECT` is answered `200`, and
/// a real client given the proxy URL without its userinfo cannot use it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_broker_admits_only_a_client_holding_the_session_proxy_secret() {
    use base64::Engine as _;
    let fx = Fixture::start().await;
    let connect = |host: &str, auth: &str| {
        format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n{auth}\r\n")
    };
    let secret = fx.proxy_secret.expose().to_string();
    // The secret with its last character changed. The secret is hex, so one
    // fixed replacement character would equal the original one time in 16 and
    // send the right secret as the "wrong" one.
    let last = if secret.ends_with('0') { '1' } else { '0' };
    let wrong = format!("{}{last}", &secret[..secret.len() - 1]);
    assert_ne!(wrong, secret, "the wrong secret differs from the right one");
    let cases = [
        ("no Proxy-Authorization", connect(API_HOST, "")),
        (
            "a wrong secret",
            connect(API_HOST, &basic_proxy_authorization(PROXY_USERNAME, &wrong)),
        ),
        (
            "the secret as the username, no password",
            connect(API_HOST, &basic_proxy_authorization(&secret, "")),
        ),
        (
            "the secret under the Bearer scheme",
            connect(
                API_HOST,
                &format!("Proxy-Authorization: Bearer {secret}\r\n"),
            ),
        ),
        (
            "the secret in Basic without base64",
            connect(
                API_HOST,
                &format!("Proxy-Authorization: Basic {PROXY_USERNAME}:{secret}\r\n"),
            ),
        ),
        (
            "the right header twice",
            connect(API_HOST, &format!("{0}{0}", fx.proxy_authorization())),
        ),
        (
            "the right secret with a trailing byte",
            connect(
                API_HOST,
                &format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    base64::engine::general_purpose::STANDARD
                        .encode(format!("{PROXY_USERNAME}:{secret}x"))
                ),
            ),
        ),
        ("an unlisted host, no secret", connect(UNRELATED_HOST, "")),
    ];
    for (label, request) in &cases {
        let mut stream = TcpStream::connect(fx.proxy_addr).await.expect("connect to the broker");
        stream.write_all(request.as_bytes()).await.expect("send");
        // A refusal closes the connection; a broker that admitted the request
        // would keep it open for the tunnel, so the read is bounded.
        let mut answer = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_to_end(&mut answer),
        )
        .await;
        let answer = String::from_utf8_lossy(&answer).to_string();
        assert!(answer.starts_with("HTTP/1.1 407"), "{label}: {answer}");
        assert!(
            answer.contains(&format!(
                "{REFUSAL_HEADER}: connector_broker_proxy_authentication_required"
            )),
            "{label}: {answer}"
        );
        assert!(
            answer.to_ascii_lowercase().contains("proxy-authenticate: basic"),
            "{label}: {answer}"
        );
        assert!(
            !answer.contains(&secret),
            "{label}: the answer echoes no secret"
        );
    }

    // With the secret, the same CONNECT opens the tunnel.
    let mut stream = TcpStream::connect(fx.proxy_addr).await.expect("connect to the broker");
    stream
        .write_all(connect(API_HOST, &fx.proxy_authorization()).as_bytes())
        .await
        .expect("send");
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await.expect("read the CONNECT answer");
        head.push(byte[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    drop(stream);

    // A real client given the proxy without its userinfo cannot use it.
    let bare = format!("http://{}", fx.proxy_addr);
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(fx.session_ca.cert_pem.as_bytes()).expect("session CA"),
        )
        .proxy(reqwest::Proxy::https(bare.as_str()).expect("proxy"))
        .build()
        .expect("client");
    let refused = client
        .get(format!("https://{API_HOST}/v1/charges"))
        .header("Authorization", format!("Bearer {}", placeholder()))
        .send()
        .await;
    assert!(refused.is_err(), "the tunnel is not opened: {refused:?}");

    assert_eq!(fx.api.connections(), 0, "nothing was dialled");
    assert_eq!(fx.unrelated.connections(), 0);
    assert_eq!(fx.lends().await, 0, "nothing was lent");
}

/// The request half: the broker substitutes a placeholder only in
/// the one header its credential authenticates with (`Authorization: Bearer`
/// for every binding here). A placeholder in any other header (one the
/// upstream might reflect, `X-Pair`, or a vendor-style `X-Api-Key`) is
/// refused with `broker_ref_outside_auth_header` before the secret is read, so
/// the upstream never receives it; so is the right header in another form or
/// sent twice. The control, one variable changed: the same placeholder in the
/// authenticating header alone is substituted there and nowhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_placeholder_outside_the_authenticating_header_is_refused_by_the_running_broker() {
    let fx = Fixture::start().await;
    let client = fx.client();
    let bearer = format!("Bearer {}", placeholder());
    let url = format!("https://{API_HOST}/v1/charges");

    let cases: Vec<(&str, reqwest::RequestBuilder, &str)> = vec![
        (
            "a reflected header beside the authenticating one",
            client
                .get(&url)
                .header("authorization", &bearer)
                .header("x-pair", format!("a={};b=1", placeholder())),
            "broker_ref_outside_auth_header",
        ),
        (
            "a vendor-style key header alone",
            client.get(&url).header("x-api-key", placeholder()),
            "broker_ref_outside_auth_header",
        ),
        (
            "the authenticating header without its scheme",
            client.get(&url).header("authorization", placeholder()),
            "broker_ref_auth_header_malformed",
        ),
        (
            "the authenticating header with text around the placeholder",
            client
                .get(&url)
                .header("authorization", format!("Bearer {} extra", placeholder())),
            "broker_ref_auth_header_malformed",
        ),
    ];
    for (what, request, code) in cases {
        let response = request.send().await.unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(response.status(), 403, "{what}");
        assert_eq!(refusal_of(&response), code, "{what}");
        let body = response.text().await.expect("body");
        assert!(!body.contains(SECRET), "{what}: {body}");
    }
    assert!(
        fx.api.requests().is_empty(),
        "the upstream recorded no request, so it never saw the secret"
    );
    assert_eq!(fx.lends().await, 0, "no refusal read the secret");

    // The control: the placeholder in the authenticating header alone.
    let response = client
        .get(&url)
        .header("authorization", &bearer)
        .header("x-pair", "a=1;b=2")
        .send()
        .await
        .expect("the authenticating header alone is served");
    assert_eq!(response.status(), 200);
    let received = fx.api.requests();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].header("authorization"),
        Some(format!("Bearer {SECRET}").as_str()),
        "the secret is substituted into the authenticating header"
    );
    assert_eq!(received[0].header("x-pair"), Some("a=1;b=2"));
    assert!(
        received[0].headers.iter().filter(|(_, v)| v.contains(SECRET)).count() == 1,
        "and into no other header"
    );
    assert_eq!(fx.lends().await, 1);
}

/// Every form of the secret the response check claims to catch, for
/// asserting that a client received none of them.
fn secret_forms() -> Vec<(&'static str, String)> {
    ECHO_ENCODINGS
        .iter()
        .map(|encoding| (*encoding, encode_echo(encoding, SECRET.as_bytes())))
        .collect()
}

/// Whether any byte the client received carries the secret in a form
/// [`secret_forms`] or the base64 of the whole reflected header names.
fn leaks_secret(received: &str) -> Option<String> {
    let reflected = format!("Bearer {SECRET}");
    for (encoding, form) in secret_forms() {
        if received.contains(&form) {
            return Some(format!("{encoding} of the secret"));
        }
    }
    for encoding in ECHO_ENCODINGS {
        if received.contains(&encode_echo(encoding, reflected.as_bytes())) {
            return Some(format!("{encoding} of the reflected header"));
        }
    }
    None
}

/// The response half: an upstream that reflects the request's
/// `Authorization` header (an error body that quotes it, a response header
/// that names it) must not hand the substituted secret back to the client.
/// For every encoding of [`ECHO_ENCODINGS`], in the body and in a header, the
/// broker answers `502 connector_broker_response_echoes_credential` instead
/// of the upstream's answer, and nothing the client receives carries the
/// secret. The upstream did receive the secret (the request was sent), which
/// is what makes the reflection real rather than a fixture that never had the
/// secret to reflect. An answer under a content coding the broker cannot read
/// is refused too, and the broker asks the upstream for an uncoded answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upstream_that_reflects_the_credential_does_not_hand_it_to_the_client() {
    let fx = Fixture::start().await;
    let client = fx.client();
    let bearer = format!("Bearer {}", placeholder());

    let mut sent = 0;
    for route in ["/echo-body", "/echo-header"] {
        for encoding in ECHO_ENCODINGS {
            let what = format!("{route} {encoding}");
            let response = client
                .get(format!("https://{API_HOST}{route}?enc={encoding}"))
                .header("authorization", &bearer)
                .send()
                .await
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            sent += 1;
            let status = response.status();
            let code = refusal_of(&response);
            let headers = format!("{:?}", response.headers());
            let body = response.text().await.expect("body");
            assert_eq!(leaks_secret(&headers), None, "{what}: headers {headers}");
            assert_eq!(leaks_secret(&body), None, "{what}: body {body}");
            assert_eq!(status, 502, "{what}");
            assert_eq!(
                code, "connector_broker_response_echoes_credential",
                "{what}"
            );
        }
    }
    // The upstream really was sent the secret every time: the reflection is real.
    let received = fx.api.requests();
    assert_eq!(received.len(), sent);
    for request in &received {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {SECRET}").as_str())
        );
        assert_eq!(
            request.header("accept-encoding"),
            Some("identity"),
            "the broker asks for an answer it can read"
        );
    }

    // A content coding the broker cannot decode cannot be checked, so it is
    // refused rather than passed on unread.
    let response = client
        .get(format!("https://{API_HOST}/echo-br"))
        .header("authorization", &bearer)
        .header("accept-encoding", "br")
        .send()
        .await
        .expect("the br answer");
    assert_eq!(response.status(), 502);
    assert_eq!(
        refusal_of(&response),
        "connector_broker_response_not_scannable"
    );

    // The control: an answer that does not reflect the secret is delivered.
    let response = client
        .get(format!("https://{API_HOST}/v1/charges"))
        .header("authorization", &bearer)
        .send()
        .await
        .expect("an ordinary answer");
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.expect("body"), "{\"ok\":true}");
}

/// A reflected secret split across the chunks of a chunked
/// upstream body (the mock writes the two halves as separate chunks, 50 ms
/// apart, so they reach the broker as separate reads) is still caught: the
/// check runs over the body the broker assembled, not over each chunk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reflected_secret_split_across_body_chunks_is_still_caught() {
    let fx = Fixture::start().await;
    let response = fx
        .client()
        .get(format!("https://{API_HOST}/echo-chunked"))
        .header("authorization", format!("Bearer {}", placeholder()))
        .send()
        .await
        .expect("the chunked answer");
    let status = response.status();
    let code = refusal_of(&response);
    let body = response.text().await.expect("body");
    assert_eq!(leaks_secret(&body), None, "body {body}");
    assert_eq!(status, 502);
    assert_eq!(code, "connector_broker_response_echoes_credential");
    let received = fx.api.requests();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].header("authorization"),
        Some(format!("Bearer {SECRET}").as_str())
    );
}
