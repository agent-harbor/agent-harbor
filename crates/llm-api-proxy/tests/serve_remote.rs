// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm-api-proxy serve-remote`: the remote proxy's TLS-first listener, CA
//! lifecycle, published certificate, device-token authentication and routing
//! (`specs/Remote-LLM-Proxy.md`; milestone M1 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Every test runs the real `llm-api-proxy` binary as a separate process on a
//! `127.0.0.1` port, with its own state directory, and talks to it over real
//! sockets with real TLS (rustls clients that trust only the proxy's CA).
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (a throwaway CA and a
//!   `localhost` leaf, as in `tests/raw_tls_mitm.rs`) stands in for the
//!   provider; the proxy reaches it through `--route
//!   api.anthropic.com=https://localhost:<port>` and trusts its CA through
//!   `--upstream-ca-cert`. Justification: external determinism and no metered
//!   or credentialed calls to a real provider. It counts accepted TCP
//!   connections, which is how the tests prove that a refused request never
//!   caused an upstream connection.
//! - **Decoy listener.** A loopback TCP listener that is *not* in the route
//!   table stands in for an arbitrary non-provider host. Justification:
//!   blast-radius containment; it counts accepted connections so a refused
//!   `CONNECT` is proven not to have dialed it.
//!
//! The device tokens are throwaway test values listed (as SHA-256 digests) in
//! a static token file; nothing here touches a real credential.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use llm_api_proxy::mitm::{GeneratedCa, generate_ca, issue_server_certificate};
use llm_api_proxy::remote::DeviceToken;
use llm_api_proxy::remote::ca as remote_ca;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{Duration, sleep, timeout};
use tokio_rustls::rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const PROVIDER_HOST: &str = "api.anthropic.com";
const PUBLIC_NAME: &str = "localhost";
const VALID_TOKEN: &str = "ahpx_test_valid_device_token_0001";
const UNKNOWN_TOKEN: &str = "ahpx_test_unknown_device_token_0002";
const DEVICE_ID: &str = "test-device-1";
const PROVIDER_BODY: &str = r#"{"ok":true,"source":"simulated-provider"}"#;
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

/// Per-test log file (AGENTS.md: every test writes a unique log; failures
/// name the file instead of flooding the console).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-serve-remote-tests");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    #[track_caller]
    fn check(&mut self, condition: bool, message: impl AsRef<str>) {
        if condition {
            self.line(format!("ok: {}", message.as_ref()));
        } else {
            self.fail(message);
        }
    }

    #[track_caller]
    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.line(format!("FAILURE: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} (full log: {}, {size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// Simulated provider and decoy
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ObservedRequest {
    head: String,
    body: Vec<u8>,
}

impl ObservedRequest {
    fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    fn has_header(&self, name: &str) -> bool {
        self.head.lines().skip(1).any(|line| {
            line.split_once(':')
                .is_some_and(|(header, _)| header.trim().eq_ignore_ascii_case(name))
        })
    }
}

/// Read one HTTP/1.1 request (head and `content-length` body).
async fn read_request<S>(stream: &mut S) -> Option<(String, Vec<u8>)>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);
    Some((head, body))
}

/// Loopback HTTPS provider simulator that counts accepted TCP connections.
struct ProviderSim {
    addr: SocketAddr,
    ca_path: PathBuf,
    accepted: Arc<AtomicUsize>,
    requests: mpsc::UnboundedReceiver<ObservedRequest>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ProviderSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ProviderSim {
    async fn start(dir: &Path) -> Self {
        let ca = generate_ca("agent-harbor-test-provider-ca").expect("provider CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
            .expect("provider leaf");
        let ca_path = dir.join("provider-ca.pem");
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
        let addr = listener.local_addr().expect("provider addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let (tx, requests) = mpsc::unbounded_channel();
        let counter = accepted.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some((head, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let _ = tx.send(ObservedRequest { head, body });
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PROVIDER_BODY}",
                        PROVIDER_BODY.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            addr,
            ca_path,
            accepted,
            requests,
            task,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn route_arg(&self) -> String {
        format!("{PROVIDER_HOST}=https://localhost:{}", self.addr.port())
    }

    async fn next_request(&mut self, log: &mut TestLog) -> ObservedRequest {
        match timeout(STEP_TIMEOUT, self.requests.recv()).await {
            Ok(Some(request)) => {
                log.line(format!("provider saw: {}", request.request_line()));
                request
            }
            _ => log.fail("the simulated provider received no request"),
        }
    }
}

/// Loopback TCP listener outside the route table; counts accepted connections.
struct Decoy {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Decoy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Decoy {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind decoy");
        let addr = listener.local_addr().expect("decoy addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(b"decoy").await;
            }
        });
        Self {
            addr,
            accepted,
            task,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// The proxy process
// ---------------------------------------------------------------------------

/// Everything a test needs to (re)start a proxy on one state directory.
struct ProxySetup {
    work: PathBuf,
    state_dir: PathBuf,
    tokens_file: PathBuf,
    routes: Vec<String>,
    upstream_ca: Option<PathBuf>,
}

impl ProxySetup {
    fn new(work: &Path) -> Self {
        let tokens_file = work.join("device-tokens");
        std::fs::write(
            &tokens_file,
            format!(
                "# throwaway test token\n{} {DEVICE_ID}\n",
                DeviceToken::new(VALID_TOKEN).sha256_hex()
            ),
        )
        .expect("write token file");
        Self {
            work: work.to_path_buf(),
            // Not created up front: serve-remote creates it.
            state_dir: work.join("state"),
            tokens_file,
            routes: Vec::new(),
            upstream_ca: None,
        }
    }

    fn with_provider(mut self, provider: &ProviderSim) -> Self {
        self.routes.push(provider.route_arg());
        self.upstream_ca = Some(provider.ca_path.clone());
        self
    }

    fn ca_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca.pem")).expect("read ca.pem")
    }

    fn key_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca-key.pem")).expect("read ca-key.pem")
    }

    async fn start(&self, log: &mut TestLog, run: &str) -> ProxyProcess {
        let stdout_path = self.work.join(format!("proxy-{run}.stdout"));
        let stderr_path = self.work.join(format!("proxy-{run}.stderr"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
        command
            .arg("serve-remote")
            .args(["--listen", "127.0.0.1:0"])
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME])
            .arg("--device-tokens")
            .arg(&self.tokens_file);
        for route in &self.routes {
            command.args(["--route", route]);
        }
        if let Some(ca) = &self.upstream_ca {
            command.arg("--upstream-ca-cert").arg(ca);
        }
        // Maximum verbosity, so the key-material scan covers every log line.
        command
            .env("RUST_LOG", "trace")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
            .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
        let child = command.spawn().expect("spawn serve-remote");
        let mut process = ProxyProcess {
            child,
            stdout_path,
            stderr_path,
            addr: None,
            ca_sha256: String::new(),
        };
        process.wait_ready(log).await;
        process
    }

    /// `serve-remote rotate-ca` on this state directory.
    fn rotate_ca(&self, log: &mut TestLog) {
        let output = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
            .args(["serve-remote", "rotate-ca", "--state-dir"])
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME])
            .output()
            .expect("run rotate-ca");
        log.line(format!(
            "rotate-ca: {} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        log.check(output.status.success(), "rotate-ca exits successfully");
    }
}

struct ProxyProcess {
    child: Child,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    addr: Option<SocketAddr>,
    ca_sha256: String,
}

impl Drop for ProxyProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ProxyProcess {
    async fn wait_ready(&mut self, log: &mut TestLog) {
        const MARKER: &str = "serve-remote listening on ";
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let stdout = std::fs::read_to_string(&self.stdout_path).unwrap_or_default();
            if let Some(line) = stdout.lines().find(|line| line.contains(MARKER)) {
                let rest = &line[line.find(MARKER).expect("marker") + MARKER.len()..];
                let mut parts = rest.split_whitespace();
                let addr = parts.next().and_then(|addr| addr.parse().ok());
                let sha = parts
                    .next()
                    .and_then(|field| field.strip_prefix("ca_sha256="))
                    .unwrap_or_default();
                log.line(format!("proxy ready: {line}"));
                self.addr = addr;
                self.ca_sha256 = sha.to_string();
                if self.addr.is_none() {
                    log.fail(format!("cannot parse the ready line {line:?}"));
                }
                return;
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                log.line(format!(
                    "stderr: {}",
                    std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
                ));
                log.fail(format!("serve-remote exited before it was ready: {status}"));
            }
            if tokio::time::Instant::now() > deadline {
                log.fail("serve-remote did not report readiness within 60s");
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    fn addr(&self) -> SocketAddr {
        self.addr.expect("proxy address")
    }

    /// Everything the process wrote so far.
    fn output(&self) -> String {
        format!(
            "{}\n{}",
            std::fs::read_to_string(&self.stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
        )
    }
}

// ---------------------------------------------------------------------------
// Clients
// ---------------------------------------------------------------------------

fn client_config(ca_pem: &str) -> Arc<ClientConfig> {
    client_config_with_alpn(ca_pem, b"http/1.1")
}

fn client_config_with_alpn(ca_pem: &str, alpn: &[u8]) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
        roots.add(cert.expect("CA PEM")).expect("add root");
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("client TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![alpn.to_vec()];
    Arc::new(config)
}

/// TLS to the proxy listener, trusting only `ca_pem`, as `localhost`.
async fn listener_tls(
    addr: SocketAddr,
    ca_pem: &str,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await?;
    TlsConnector::from(client_config(ca_pem))
        .connect(ServerName::try_from(PUBLIC_NAME).expect("server name"), tcp)
        .await
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl HttpResponse {
    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Write `request`, read until the peer closes, and parse the response.
async fn exchange<S>(stream: &mut S, request: &[u8]) -> HttpResponse
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.write_all(request).await.expect("write request");
    stream.flush().await.expect("flush request");
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        match timeout(STEP_TIMEOUT, stream.read(&mut chunk))
            .await
            .expect("response timed out")
        {
            Ok(0) => break,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
            // A peer that closes without close_notify still delivered its bytes.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => panic!("read response: {error}"),
        }
    }
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> HttpResponse {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no response head in {:?}", String::from_utf8_lossy(raw)));
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("status code");
    let mut body = raw[end + 4..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    HttpResponse { status, head, body }
}

fn dechunk(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = input.windows(2).position(|window| window == b"\r\n") else {
            return out;
        };
        let size = usize::from_str_radix(
            std::str::from_utf8(&input[..line_end]).expect("chunk size").trim(),
            16,
        )
        .expect("chunk size hex");
        input = &input[line_end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
}

/// One request over a fresh TLS connection to the listener.
async fn fetch(addr: SocketAddr, ca_pem: &str, request: &str) -> HttpResponse {
    let mut tls = listener_tls(addr, ca_pem).await.expect("TLS to listener");
    exchange(&mut tls, request.as_bytes()).await
}

fn get(path: &str, auth: Option<&str>) -> String {
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    format!("GET {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{auth}\r\n")
}

fn post(path: &str, auth: Option<&str>, body: &str) -> String {
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "POST {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nx-test-header: preserved\r\n{auth}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// Send `CONNECT target` over TLS to the listener. Returns the response head
/// and, on `200`, the open tunnel.
async fn connect_tunnel(
    addr: SocketAddr,
    ca_pem: &str,
    target: &str,
    auth: Option<&str>,
) -> (
    u16,
    String,
    Option<tokio_rustls::client::TlsStream<TcpStream>>,
) {
    let mut tls = listener_tls(addr, ca_pem).await.expect("TLS to listener");
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    tls.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n").as_bytes())
        .await
        .expect("write CONNECT");
    tls.flush().await.expect("flush CONNECT");
    // Read the head byte by byte so no tunnel bytes are consumed.
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tls.read(&mut byte))
            .await
            .expect("CONNECT response timed out")
        {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    (status, head, (status == 200).then_some(tls))
}

/// TLS through an open tunnel to `host`, trusting only `ca_pem`.
async fn tunnel_tls<S>(
    tunnel: S,
    ca_pem: &str,
    host: &str,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    TlsConnector::from(client_config(ca_pem))
        .connect(
            ServerName::try_from(host.to_string()).expect("server name"),
            tunnel,
        )
        .await
}

fn intercepted_post(body: &str) -> String {
    intercepted_post_to(PROVIDER_HOST, "/v1/messages", body)
}

fn intercepted_post_to(host: &str, target: &str, body: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Like [`exchange`], but `None` when the peer closes or fails without
/// sending a response head (a refused connection).
async fn try_exchange<S>(stream: &mut S, request: &[u8]) -> Option<HttpResponse>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.write_all(request).await.ok()?;
    stream.flush().await.ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        match timeout(STEP_TIMEOUT, stream.read(&mut chunk))
            .await
            .expect("response timed out")
        {
            Ok(0) | Err(_) => break,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
        }
    }
    raw.windows(4).any(|window| window == b"\r\n\r\n").then(|| parse_response(&raw))
}

/// Open an authenticated `CONNECT` tunnel to `connect_host:443` and speak TLS
/// inside it with SNI `sni`, offering only `alpn`.
async fn authenticated_tunnel_tls(
    proxy: &ProxyProcess,
    ca_pem: &str,
    connect_host: &str,
    sni: &str,
    alpn: &[u8],
) -> std::io::Result<tokio_rustls::client::TlsStream<tokio_rustls::client::TlsStream<TcpStream>>> {
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        ca_pem,
        &format!("{connect_host}:443"),
        Some(&bearer(VALID_TOKEN)),
    )
    .await;
    assert_eq!(status, 200, "CONNECT {connect_host}: {head:?}");
    TlsConnector::from(client_config_with_alpn(ca_pem, alpn))
        .connect(
            ServerName::try_from(sni.to_string()).expect("server name"),
            tunnel.expect("tunnel"),
        )
        .await
}

/// One HTTP/2 POST with `:authority` `authority` over `tls`; the status.
async fn h2_post_status<S>(tls: S, authority: &str) -> anyhow::Result<u16>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut client, connection) = h2::client::handshake(tls).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{authority}/v1/messages"))
        .header("content-type", "application/json")
        .body(())?;
    let (response, mut send) = client.send_request(request, false)?;
    send.send_data(bytes::Bytes::from_static(b"{}"), true)?;
    let response = timeout(STEP_TIMEOUT, response).await??;
    let status = response.status().as_u16();
    let mut body = response.into_body();
    while let Some(chunk) = timeout(STEP_TIMEOUT, body.data()).await? {
        let chunk = chunk?;
        let _ = body.flow_control().release_capacity(chunk.len());
    }
    Ok(status)
}

// ---------------------------------------------------------------------------
// Key-material checks
// ---------------------------------------------------------------------------

/// Fails if `haystack` holds the key PEM's base64 body, any 32+ character
/// line of it, or a PEM private-key marker.
fn assert_no_key_material(log: &mut TestLog, label: &str, haystack: &str, key_pem: &str) {
    let body_lines: Vec<&str> = key_pem
        .lines()
        .filter(|line| !line.starts_with("-----") && line.len() >= 32)
        .collect();
    let compact: String = haystack.chars().filter(|c| !c.is_whitespace()).collect();
    let joined: String = body_lines.concat();
    log.check(
        !body_lines.is_empty(),
        "the key PEM has a base64 body to scan for",
    );
    log.check(
        !compact.contains(&joined),
        format!("{label}: no full key body"),
    );
    for line in &body_lines {
        log.check(
            !haystack.contains(line),
            format!("{label}: no key PEM line"),
        );
    }
    log.check(
        !haystack.contains("PRIVATE KEY"),
        format!("{label}: no PEM private-key marker"),
    );
}

fn spki_of_cert(cert_pem: &str) -> Vec<u8> {
    let der = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .next()
        .expect("one certificate")
        .expect("certificate PEM");
    let (_, cert) = x509_parser::parse_x509_certificate(der.as_ref()).expect("parse certificate");
    cert.public_key().raw.to_vec()
}

fn fetch_json(response: &HttpResponse) -> serde_json::Value {
    serde_json::from_slice(&response.body).expect("proxy-ca.json is JSON")
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn serve_remote_generates_ca_once_with_0600_key_and_never_serves_key() {
    let mut log = TestLog::new("serve_remote_generates_ca_once");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path());
    log.check(
        !setup.state_dir.exists(),
        "the state directory starts absent",
    );

    let first = setup.start(&mut log, "first").await;
    let ca_pem = setup.ca_pem();
    let key_pem = setup.key_pem();
    let ca_json = std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json");

    // Vacuity guard: the key exists and is the certificate's key.
    let key = rcgen::KeyPair::from_pem(&key_pem).expect("ca-key.pem parses as a private key");
    log.check(
        key.public_key_der() == spki_of_cert(&ca_pem),
        "ca-key.pem is the private key of ca.pem",
    );
    #[cfg(unix)]
    {
        log.check(
            mode_of(&setup.state_dir.join("ca-key.pem")) == 0o600,
            "ca-key.pem is 0600",
        );
        log.check(
            mode_of(&setup.state_dir.join("ca.pem")) == 0o644,
            "ca.pem is 0644",
        );
    }

    // Collect every response body the listener gives, authenticated or not.
    let addr = first.addr();
    let valid = bearer(VALID_TOKEN);
    let mut bodies = Vec::new();
    let pem_response = fetch(
        addr,
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        pem_response.status == 200,
        "proxy-ca.pem is served without a token",
    );
    // Negative control: the scan reads real bodies (the certificate is there).
    log.check(
        pem_response.body_text() == ca_pem,
        "proxy-ca.pem body is exactly ca.pem",
    );
    bodies.push(("proxy-ca.pem", pem_response));
    let json_response = fetch(
        addr,
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.json", None),
    )
    .await;
    log.check(
        json_response.status == 200,
        "proxy-ca.json is served without a token",
    );
    bodies.push(("proxy-ca.json", json_response));
    for (path, auth) in [
        ("/", None),
        ("/ca-key.pem", None),
        ("/.well-known/agent-harbor/ca-key.pem", None),
        ("/", Some(valid.as_str())),
        ("/ca-key.pem", Some(valid.as_str())),
        ("/.well-known/agent-harbor/ca-key.pem", Some(valid.as_str())),
        (
            "/.well-known/agent-harbor/proxy-ca-key.pem",
            Some(valid.as_str()),
        ),
        ("/p/state/ca-key.pem", Some(valid.as_str())),
    ] {
        let response = fetch(addr, &ca_pem, &get(path, auth)).await;
        log.line(format!(
            "GET {path} auth={} -> {}",
            auth.is_some(),
            response.status
        ));
        log.check(response.status != 200, format!("GET {path} is not served"));
        bodies.push((path, response));
    }
    for (label, response) in &bodies {
        let text = format!("{}\r\n\r\n{}", response.head, response.body_text());
        assert_no_key_material(&mut log, label, &text, &key_pem);
    }

    // Restart: the CA is reused, not regenerated.
    let first_output = first.output();
    let first_sha = first.ca_sha256.clone();
    drop(first);
    let second = setup.start(&mut log, "second").await;
    log.check(
        second.ca_sha256 == first_sha,
        "the CA fingerprint survives a restart",
    );
    log.check(
        setup.ca_pem() == ca_pem,
        "ca.pem is unchanged after a restart",
    );
    log.check(
        setup.key_pem() == key_pem,
        "ca-key.pem is unchanged after a restart",
    );
    log.check(
        std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json") == ca_json,
        "ca.json is unchanged after a restart",
    );
    let pem_again = fetch(
        second.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        pem_again.body_text() == ca_pem,
        "the restarted proxy serves the same CA",
    );

    // Logs of both runs hold no key material and no device token.
    let output = format!("{first_output}\n{}", second.output());
    log.check(
        output.contains(&first_sha),
        "the scanned logs are the proxy's real output",
    );
    assert_no_key_material(&mut log, "proxy logs", &output, &key_pem);
    log.check(
        !output.contains(VALID_TOKEN),
        "proxy logs hold no device token",
    );
}

#[tokio::test]
async fn serve_remote_ca_json_matches_served_pem() {
    let mut log = TestLog::new("serve_remote_ca_json_matches_served_pem");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path());
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let pem = fetch(
        proxy.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await
    .body_text();
    let json_response = fetch(
        proxy.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.json", None),
    )
    .await;
    log.check(
        json_response
            .head
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "proxy-ca.json is served as JSON",
    );
    let json = fetch_json(&json_response);
    log.line(format!("proxy-ca.json: {json}"));

    let keys: std::collections::BTreeSet<&str> =
        json.as_object().expect("object").keys().map(String::as_str).collect();
    log.check(
        keys == ["name_constraints", "not_after", "rotated_at", "sha256"].into_iter().collect(),
        "proxy-ca.json has exactly sha256, not_after, name_constraints and rotated_at",
    );

    let inspected = remote_ca::inspect(&pem).expect("served PEM is one certificate");
    let sha = json["sha256"].as_str().expect("sha256 string");
    // Vacuity guards.
    log.check(
        sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "sha256 is 64 hex characters",
    );
    let constraints: remote_ca::NameConstraintSet =
        serde_json::from_value(json["name_constraints"].clone()).expect("name_constraints");
    log.check(
        !constraints.permitted_dns.is_empty(),
        "name_constraints is non-empty",
    );

    log.check(
        sha == inspected.sha256,
        "sha256 equals the fingerprint of the served DER",
    );
    let not_after: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(json["not_after"].clone()).expect("not_after");
    log.check(
        not_after == inspected.not_after,
        "not_after equals the served certificate's",
    );
    log.check(
        Some(&constraints)
            == inspected.name_constraints.as_ref().map(|extension| &extension.constraints),
        "name_constraints equal the served certificate's extension",
    );
    log.check(
        proxy.ca_sha256 == sha,
        "the startup line reports the same fingerprint",
    );

    // Negative control: an unrelated CA has a different fingerprint.
    let unrelated: GeneratedCa = remote_ca::generate("unrelated", &[]).expect("unrelated CA");
    log.check(
        remote_ca::fingerprint(&unrelated.cert_der) != sha,
        "an unrelated CA's fingerprint differs",
    );
}

#[tokio::test]
async fn serve_remote_rejects_missing_and_unknown_token_before_upstream_connection() {
    let mut log = TestLog::new("serve_remote_rejects_missing_and_unknown_token");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let addr = proxy.addr();
    let target = format!("{PROVIDER_HOST}:443");
    let unknown = bearer(UNKNOWN_TOKEN);

    // CONNECT: missing -> 407, unknown or malformed -> 401.
    let (status, head, _) = connect_tunnel(addr, &ca_pem, &target, None).await;
    log.line(format!("CONNECT without token: {head:?}"));
    log.check(status == 407, "CONNECT without Proxy-Authorization is 407");
    log.check(
        head.to_ascii_lowercase().contains("proxy-authenticate: bearer"),
        "the 407 carries a Proxy-Authenticate challenge",
    );
    let (status, _, _) = connect_tunnel(addr, &ca_pem, &target, Some(&unknown)).await;
    log.check(status == 401, "CONNECT with an unknown token is 401");
    let (status, _, _) = connect_tunnel(addr, &ca_pem, &target, Some("Bearer")).await;
    log.check(
        status == 401,
        "CONNECT with a malformed Proxy-Authorization is 401",
    );

    // Base-URL: the same.
    let path = format!("/p/{PROVIDER_HOST}/v1/messages");
    let response = fetch(addr, &ca_pem, &post(&path, None, "{}")).await;
    log.check(
        response.status == 407,
        "base-URL request without a token is 407",
    );
    let response = fetch(addr, &ca_pem, &post(&path, Some(&unknown), "{}")).await;
    log.check(
        response.status == 401,
        "base-URL request with an unknown token is 401",
    );

    // None of them reached the provider.
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 0,
        "no rejected request opened an upstream connection",
    );

    // Vacuity guard and negative control: a valid token gets through.
    let response = fetch(
        addr,
        &ca_pem,
        &post(&path, Some(&bearer(VALID_TOKEN)), "{}"),
    )
    .await;
    log.line(format!(
        "valid base-URL: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(response.status == 200, "a valid token is forwarded");
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the valid request gets the provider's body",
    );
    provider.next_request(&mut log).await;
    log.check(
        provider.accepted() == 1,
        "the valid request is the first upstream connection",
    );
}

#[tokio::test]
async fn serve_remote_refuses_unrouted_connect_without_dialing() {
    let mut log = TestLog::new("serve_remote_refuses_unrouted_connect");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let decoy = Decoy::start().await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let valid = bearer(VALID_TOKEN);

    // Vacuity guard: the decoy is reachable directly.
    let mut direct = TcpStream::connect(decoy.addr).await.expect("decoy reachable");
    let mut greeting = [0_u8; 5];
    direct.read_exact(&mut greeting).await.expect("decoy greeting");
    log.check(
        &greeting == b"decoy" && decoy.accepted() == 1,
        "the decoy accepts a direct connection",
    );
    drop(direct);

    for target in [
        decoy.addr.to_string(),
        format!("localhost:{}", decoy.addr.port()),
        "www.example.com:443".to_string(),
    ] {
        let (status, head, tunnel) =
            connect_tunnel(proxy.addr(), &ca_pem, &target, Some(&valid)).await;
        log.line(format!("CONNECT {target}: {head:?}"));
        log.check(
            status == 403 && tunnel.is_none(),
            format!("CONNECT {target} is 403"),
        );
    }
    sleep(Duration::from_millis(300)).await;
    log.check(
        decoy.accepted() == 1,
        "the refused CONNECTs never dialed the decoy",
    );
    log.check(provider.accepted() == 0, "nor the provider");

    // Negative control: a routed host is tunnelled and intercepted.
    let (status, _, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&valid),
    )
    .await;
    log.check(status == 200, "CONNECT to a routed host is 200");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, PROVIDER_HOST)
        .await
        .expect("TLS to the routed host through the tunnel");
    let response = exchange(&mut inner, intercepted_post("{}").as_bytes()).await;
    log.check(
        response.status == 200,
        "the routed host answers through the tunnel",
    );
    provider.next_request(&mut log).await;
}

#[tokio::test]
async fn serve_remote_connect_over_tls_intercepts_routed_host() {
    let mut log = TestLog::new("serve_remote_connect_over_tls_intercepts_routed_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // Negative control: plaintext CONNECT (no listener TLS) is refused.
    let mut plain = TcpStream::connect(proxy.addr()).await.expect("connect plaintext");
    plain
        .write_all(
            format!(
                "CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\nProxy-Authorization: Bearer {VALID_TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("write plaintext CONNECT");
    let mut reply = Vec::new();
    let _ = timeout(STEP_TIMEOUT, plain.read_to_end(&mut reply)).await;
    let reply_text = String::from_utf8_lossy(&reply);
    log.line(format!("plaintext CONNECT reply: {reply_text:?}"));
    log.check(
        !reply_text.contains("200"),
        "a plaintext CONNECT is not established",
    );
    log.check(
        !reply_text.starts_with("HTTP/"),
        "the listener does not speak plaintext HTTP",
    );
    log.check(
        provider.accepted() == 0,
        "the plaintext CONNECT reached no provider",
    );

    // TLS to the listener, CONNECT, TLS to the routed host trusting only the
    // proxy CA, then a request.
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&bearer(VALID_TOKEN)),
    )
    .await;
    log.line(format!("CONNECT: {head:?}"));
    log.check(
        status == 200,
        "authenticated CONNECT to a routed host is 200",
    );
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, PROVIDER_HOST)
        .await
        .expect("the intercepted leaf chains to the proxy CA");
    let body = r#"{"model":"test-model","messages":[{"role":"user","content":"hello through the remote proxy"}]}"#;
    let response = exchange(&mut inner, intercepted_post(body).as_bytes()).await;
    log.line(format!(
        "response: {} {}",
        response.status,
        response.body_text()
    ));

    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.request_line() == "POST /v1/messages HTTP/1.1",
        "the provider receives the exact request path",
    );
    log.check(
        observed.body == body.as_bytes(),
        "the provider receives the exact body",
    );
    log.check(
        response.status == 200,
        "the client sees the provider's status",
    );
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the client sees the provider's body",
    );
    log.check(provider.accepted() == 1, "exactly one upstream connection");
}

#[tokio::test]
async fn serve_remote_base_url_prefix_routes_to_provider_host() {
    let mut log = TestLog::new("serve_remote_base_url_prefix_routes_to_provider_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let valid = bearer(VALID_TOKEN);
    let body =
        r#"{"model":"test-model","messages":[{"role":"user","content":"hello via base URL"}]}"#;

    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&valid),
            body,
        ),
    )
    .await;
    log.line(format!(
        "response: {} {}",
        response.status,
        response.body_text()
    ));
    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.request_line() == "POST /v1/messages HTTP/1.1",
        "the provider sees the path with the /p/<host> prefix stripped",
    );
    log.check(
        observed.body == body.as_bytes(),
        "the provider sees the forwarded body",
    );
    log.check(
        observed.head.contains("x-test-header: preserved"),
        "request headers are forwarded",
    );
    log.check(
        !observed.has_header("proxy-authorization"),
        "the device token is not forwarded upstream",
    );
    log.check(
        response.status == 200,
        "the client sees the provider's status",
    );
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the client sees the provider's body",
    );
    log.check(provider.accepted() == 1, "one upstream connection");

    // Negative control: unrouted prefix and missing prefix are refused.
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post("/p/www.example.com/v1/messages", Some(&valid), body),
    )
    .await;
    log.check(
        response.status == 403,
        "/p/www.example.com/ is refused with 403",
    );
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post("/v1/messages", Some(&valid), body),
    )
    .await;
    log.check(
        response.status == 404,
        "a path without the /p/ prefix is 404",
    );
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}//www.example.com/v1"),
            Some(&valid),
            body,
        ),
    )
    .await;
    log.check(
        response.status == 404,
        "a scheme-relative path cannot leave the provider",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 1,
        "the refused requests opened no upstream connection",
    );
}

#[tokio::test]
async fn serve_remote_rotate_ca_changes_fingerprint_and_rotated_at() {
    let mut log = TestLog::new("serve_remote_rotate_ca_changes_fingerprint");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);

    let first = setup.start(&mut log, "first").await;
    let old_ca = setup.ca_pem();
    let old_key = setup.key_pem();
    let old_json = fetch_json(
        &fetch(
            first.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    drop(first);

    // Negative control: a restart without rotate-ca keeps the fingerprint.
    let restarted = setup.start(&mut log, "restart").await;
    let same_json = fetch_json(
        &fetch(
            restarted.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.check(same_json == old_json, "a plain restart keeps proxy-ca.json");
    drop(restarted);

    setup.rotate_ca(&mut log);
    let new_ca = setup.ca_pem();
    let new_key = setup.key_pem();
    log.check(new_key != old_key, "rotate-ca writes a new key");
    log.check(new_ca != old_ca, "rotate-ca writes a new certificate");
    #[cfg(unix)]
    log.check(
        mode_of(&setup.state_dir.join("ca-key.pem")) == 0o600,
        "the new key is 0600",
    );

    let rotated = setup.start(&mut log, "rotated").await;
    // The old CA no longer authenticates the listener.
    log.check(
        listener_tls(rotated.addr(), &old_ca).await.is_err(),
        "the rotated listener is not trusted through the old CA",
    );
    let new_json = fetch_json(
        &fetch(
            rotated.addr(),
            &new_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.line(format!("old: {old_json}\nnew: {new_json}"));
    let old_sha = old_json["sha256"].as_str().expect("old sha256");
    let new_sha = new_json["sha256"].as_str().expect("new sha256");
    for sha in [old_sha, new_sha] {
        log.check(
            sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "fingerprints are well-formed",
        );
    }
    log.check(
        old_sha != new_sha,
        "proxy-ca.json reports a different sha256",
    );
    log.check(
        new_sha == remote_ca::inspect(&new_ca).expect("new CA").sha256,
        "the new sha256 is the new ca.pem's",
    );
    let old_rotated: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(old_json["rotated_at"].clone()).expect("old rotated_at");
    let new_rotated: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(new_json["rotated_at"].clone()).expect("new rotated_at");
    log.check(new_rotated > old_rotated, "rotated_at moves forward");

    // Intercepted leaves chain to the new CA, and not to the old one.
    let valid = bearer(VALID_TOKEN);
    let target = format!("{PROVIDER_HOST}:443");
    let (status, _, tunnel) = connect_tunnel(rotated.addr(), &new_ca, &target, Some(&valid)).await;
    log.check(status == 200, "CONNECT after rotation is 200");
    log.check(
        tunnel_tls(tunnel.expect("tunnel"), &old_ca, PROVIDER_HOST).await.is_err(),
        "the intercepted leaf does not chain to the old CA",
    );
    let (_, _, tunnel) = connect_tunnel(rotated.addr(), &new_ca, &target, Some(&valid)).await;
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &new_ca, PROVIDER_HOST)
        .await
        .expect("the intercepted leaf chains to the new CA");
    let response = exchange(&mut inner, intercepted_post("{}").as_bytes()).await;
    log.check(
        response.status == 200,
        "interception works under the new CA",
    );
    provider.next_request(&mut log).await;
}

/// A running proxy switches to a rotated CA for new connections, without a
/// restart (rotation takes effect immediately).
#[tokio::test]
async fn serve_remote_reloads_rotated_ca_without_restart() {
    let mut log = TestLog::new("serve_remote_reloads_rotated_ca_without_restart");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path());
    let proxy = setup.start(&mut log, "only").await;
    let old_ca = setup.ca_pem();
    let before = fetch_json(
        &fetch(
            proxy.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );

    setup.rotate_ca(&mut log);
    let new_ca = setup.ca_pem();
    let served = fetch(
        proxy.addr(),
        &new_ca,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        served.body_text() == new_ca,
        "the running proxy serves the rotated CA",
    );
    let after = fetch_json(
        &fetch(
            proxy.addr(),
            &new_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.check(
        before["sha256"] != after["sha256"],
        "proxy-ca.json reports the new fingerprint",
    );
    log.check(
        listener_tls(proxy.addr(), &old_ca).await.is_err(),
        "new connections are no longer served under the old CA",
    );
}

/// A `CONNECT` tunnel is bound to the host it was opened for: inside a
/// tunnel to one provider host, neither a request for another routed
/// provider host, nor one for an unrouted host, nor an absolute-form target,
/// nor a TLS SNI for another host reaches anything upstream. The same holds
/// for HTTP/2 streams inside the tunnel.
#[tokio::test]
async fn serve_remote_connect_tunnel_is_bound_to_its_connect_host() {
    const OTHER_PROVIDER_HOST: &str = "api.openai.com";
    let mut log = TestLog::new("serve_remote_connect_tunnel_is_bound_to_its_connect_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let decoy = Decoy::start().await;
    let mut setup = ProxySetup::new(work.path()).with_provider(&provider);
    // The second provider host is routed to the same simulator, so a request
    // that reached it would be counted (and nothing contacts a real provider).
    setup.routes.push(format!(
        "{OTHER_PROVIDER_HOST}=https://localhost:{}",
        provider.addr.port()
    ));
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // HTTP/1.1, Host naming another routed provider host: 421, not forwarded.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to(OTHER_PROVIDER_HOST, "/v1/messages", "{}").as_bytes(),
    )
    .await;
    log.line(format!("Host {OTHER_PROVIDER_HOST}: {}", response.status));
    log.check(
        response.status == 421,
        "a request for another routed host inside the tunnel is 421",
    );

    // Host naming an unrouted host.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to("www.example.com", "/v1/messages", "{}").as_bytes(),
    )
    .await;
    log.check(
        response.status == 421,
        "a request for an unrouted host inside the tunnel is 421",
    );

    // Absolute-form target naming the decoy, with the tunnel's own Host.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let absolute = format!("https://localhost:{}/v1/messages", decoy.addr.port());
    let response = exchange(
        &mut inner,
        intercepted_post_to(PROVIDER_HOST, &absolute, "{}").as_bytes(),
    )
    .await;
    log.line(format!("absolute-form target: {}", response.status));
    log.check(
        response.status != 200,
        "an absolute-form target leaving the route is refused",
    );

    // TLS SNI naming another routed host than the CONNECT target.
    match authenticated_tunnel_tls(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        OTHER_PROVIDER_HOST,
        b"http/1.1",
    )
    .await
    {
        Ok(mut inner) => {
            // The Host matches the CONNECT target, so only the SNI check
            // stands between this request and the provider.
            let response = try_exchange(
                &mut inner,
                intercepted_post_to(PROVIDER_HOST, "/v1/messages", "{}").as_bytes(),
            )
            .await;
            log.line(format!(
                "SNI mismatch: {:?}",
                response.as_ref().map(|r| r.status)
            ));
            log.check(
                response.is_none_or(|response| response.status != 200),
                "a tunnel whose SNI names another host serves nothing",
            );
        }
        Err(error) => log.line(format!("SNI mismatch: handshake refused ({error})")),
    }

    // HTTP/2 stream whose :authority names another routed host.
    let inner = authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"h2")
        .await
        .expect("h2 TLS inside the tunnel");
    log.check(
        inner.get_ref().1.alpn_protocol() == Some(&b"h2"[..]),
        "the tunnel negotiates h2",
    );
    let status = h2_post_status(inner, OTHER_PROVIDER_HOST).await.expect("h2 response");
    log.check(
        status == 421,
        "an h2 stream for another routed host inside the tunnel is 421",
    );

    sleep(Duration::from_millis(300)).await;
    log.check(
        provider.accepted() == 0,
        "no misdirected request opened an upstream connection",
    );
    log.check(
        decoy.accepted() == 0,
        "the absolute-form target was never dialed",
    );

    // Negative controls: each host works through its own tunnel, over
    // HTTP/1.1 and h2, so the refusals above are the binding and not a
    // missing route.
    let mut inner = authenticated_tunnel_tls(
        &proxy,
        &ca_pem,
        OTHER_PROVIDER_HOST,
        OTHER_PROVIDER_HOST,
        b"http/1.1",
    )
    .await
    .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to(OTHER_PROVIDER_HOST, "/v1/messages", "{}").as_bytes(),
    )
    .await;
    log.check(
        response.status == 200 && response.body_text() == PROVIDER_BODY,
        "the other provider host is served through its own tunnel",
    );
    provider.next_request(&mut log).await;
    let inner = authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"h2")
        .await
        .expect("h2 TLS inside the tunnel");
    let status = h2_post_status(inner, PROVIDER_HOST).await.expect("h2 response");
    log.check(
        status == 200,
        "an h2 stream for the tunnel's own host is served",
    );
    provider.next_request(&mut log).await;
    log.check(
        provider.accepted() == 2,
        "only the two matching requests reached the provider",
    );
}

/// The token is checked on the request head: a request without a valid token
/// is refused at once, without the proxy waiting for (and buffering) the body
/// it announced.
#[tokio::test]
async fn serve_remote_refuses_unauthenticated_request_before_reading_its_body() {
    let mut log = TestLog::new("serve_remote_refuses_before_reading_body");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let path = format!("/p/{PROVIDER_HOST}/v1/messages");

    for (auth, expected) in [(None, 407), (Some(bearer(UNKNOWN_TOKEN)), 401)] {
        let auth_header = auth
            .as_deref()
            .map(|value| format!("Proxy-Authorization: {value}\r\n"))
            .unwrap_or_default();
        // Announce a large body and send none of it. A proxy that read the
        // body before authenticating would wait for it until the test's step
        // timeout (and its own 120 s read timeout).
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{auth_header}content-length: 8000000\r\n\r\n"
        );
        let mut tls = listener_tls(proxy.addr(), &ca_pem).await.expect("TLS to listener");
        let response = exchange(&mut tls, head.as_bytes()).await;
        log.line(format!("auth={} -> {}", auth.is_some(), response.status));
        log.check(
            response.status == expected,
            format!("a bodiless request is refused with {expected} on its head"),
        );
    }
    log.check(
        provider.accepted() == 0,
        "no refused request reached the provider",
    );

    // Negative control: with a valid token the announced body is read and
    // forwarded.
    let body = r#"{"model":"test-model"}"#;
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(&path, Some(&bearer(VALID_TOKEN)), body),
    )
    .await;
    log.check(response.status == 200, "a valid request is forwarded");
    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.body == body.as_bytes(),
        "the provider receives the body read after authentication",
    );
}
