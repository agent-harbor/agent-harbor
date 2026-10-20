// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(target_os = "linux")]

//! Remote LLM proxy end to end (`specs/Remote-LLM-Proxy.md`; milestone M5 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`, decisions Q5, Q6,
//! Q12, Q14, Q15, Q16): the real `ah agent start` launches an agent in remote
//! mode, from a configuration naming the proxy (`[llm-proxy]`), through the
//! real device relay, the real remote proxy and the real server.
//!
//! Topology (Q16): separate processes on separate `127.0.0.1` ports.
//!
//! - **Server:** the real `ah-rest-server` in-process on a loopback port
//!   (`RestHarness`, real database, an owner API key). `ah` resolves it
//!   through a `[servers.home]` catalog entry; it issues the device token and
//!   reports the proxy's CA fingerprint.
//! - **Proxy:** the real `llm-api-proxy serve-remote` binary with the
//!   server's introspection verifier (`--token-verifier server:<URL>`, TTL 0)
//!   and a temporary credential registry holding the one fake proxy-host key.
//! - **Device:** the real `ah` binary (`ah agent start --agent claude`), which
//!   finds the real `llm-api-proxy` for its relay.
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (throwaway CA,
//!   `localhost` leaf) that the proxy routes `api.anthropic.com` to; it
//!   records every request and counts accepted TCP connections. Every count
//!   the tests assert is taken here, outside the code under test.
//!   Justification: external determinism, no metered or credentialed calls
//!   to a real provider.
//! - **Probe agent.** `remote-proxy-probe-agent` stands in for Claude Code,
//!   pinned through the production `AH_CLAUDE_BINARY` seam: it reports its
//!   environment, argv and the files it touched, and sends one provider
//!   request the way a proxied agent does (`HTTPS_PROXY`, trust from the
//!   process-scoped CA variables, the key from `ANTHROPIC_API_KEY`). Without
//!   `HTTPS_PROXY` it connects to the simulated provider directly
//!   (`--direct-addr`), so a launch that fell back to direct access would be
//!   counted rather than leave the host. Justification: the properties under
//!   test are what the agent process was given, and a real agent would need a
//!   real provider.
//! - **TTL 0** on the proxy's introspection cache: duration reduction, so a
//!   revocation is seen on the next request.
//!
//! Every key and token is a fake test value; the device token is read back
//! from `ah`'s own owner-only token cache only to prove it is absent
//! elsewhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use llm_api_proxy::mitm::{generate_ca, issue_server_certificate};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_rustls::rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName,
};
use tokio_rustls::rustls::{self, crypto::aws_lc_rs};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const PUBLIC_NAME: &str = "localhost";
const PROVIDER_HOST: &str = "api.anthropic.com";
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
const LAUNCH_DEADLINE: Duration = Duration::from_secs(240);
const PLACEHOLDER: &str = "ah-proxy-managed";
/// The fake key of the proxy host's default Claude account: the "real"
/// credential, which exists only on the proxy host.
const HOST_CLAUDE_KEY: &str = "sk-ant-api03-fake-remote-e2e-proxy-host-key";
const HOST_CLAUDE_ACCOUNT: &str = "host-claude";
/// A key the operator exported on the device; remote mode removes it (Q12).
const OPERATOR_KEY: &str = "sk-ant-api03-fake-operator-exported-device-key";
const PROVIDER_BODY: &str = r#"{"ok":true,"source":"simulated-provider"}"#;

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-remote-llm-proxy-e2e-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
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
            self.line(format!("FAILURE: {}", message.as_ref()));
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            panic!(
                "{} (full log: {}, {size} bytes)",
                message.as_ref(),
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Simulated provider
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Seen {
    head: String,
}

impl Seen {
    fn header_values(&self, name: &str) -> Vec<String> {
        self.head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(header, _)| header.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
            .collect()
    }
}

struct Provider {
    addr: std::net::SocketAddr,
    ca_path: PathBuf,
    accepted: Arc<AtomicUsize>,
    requests: mpsc::UnboundedReceiver<Seen>,
    seen: Vec<Seen>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Provider {
    async fn start(dir: &Path) -> Self {
        let ca = generate_ca("agent-harbor-e2e-provider-ca").expect("provider CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
            .expect("provider leaf");
        let ca_path = dir.join("provider-ca.pem");
        std::fs::write(&ca_path, ca.cert_pem.as_bytes()).expect("provider CA file");
        let tls =
            rustls::ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("TLS versions")
                .with_no_client_auth()
                .with_single_cert(
                    vec![
                        CertificateDer::from(leaf.cert_der),
                        CertificateDer::from(ca.cert_der),
                    ],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
                )
                .expect("provider TLS");
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let addr = listener.local_addr().expect("provider addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let (tx, requests) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(head) = read_head(&mut stream).await else {
                        return;
                    };
                    let _ = tx.send(Seen { head });
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: \
                         {}\r\nconnection: close\r\n\r\n{PROVIDER_BODY}",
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
            seen: Vec::new(),
            task,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Every request received so far (cumulative).
    fn seen(&mut self) -> &[Seen] {
        while let Ok(request) = self.requests.try_recv() {
            self.seen.push(request);
        }
        &self.seen
    }
}

/// Read one request head (the body, if any, is not needed).
async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = timeout(STEP_TIMEOUT, stream.read(&mut chunk)).await.ok()?.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = buffer.windows(4).position(|window| window == b"\r\n\r\n")?;
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

// ---------------------------------------------------------------------------
// The real server
// ---------------------------------------------------------------------------

struct Server {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
    service_token: String,
}

impl Server {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let mut server = Self {
            harness,
            http: reqwest::Client::builder().no_proxy().build().expect("http"),
            owner_key,
            service_token: String::new(),
        };
        let (status, body) = server
            .call(
                reqwest::Method::POST,
                "/service-tokens",
                Some(json!({"name": "e2e-proxy"})),
            )
            .await;
        assert_eq!(status, 201, "mint service token: {body}");
        server.service_token = body["token"].as_str().expect("token").to_string();
        server
    }

    fn url(&self) -> String {
        self.harness.rest_url.clone()
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}/api/v1/llm-proxy{path}", self.url()))
            .header("authorization", format!("ApiKey {}", self.owner_key));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("server request");
        let status = response.status().as_u16();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn wait_for_registration(&self, sha256: &str, log: &mut TestLog) {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let (status, body) = self.call(reqwest::Method::GET, "/registration", None).await;
            if status == 200 && body["sha256"] == sha256 {
                log.line(format!("registration: {body}"));
                return;
            }
            log.check(
                tokio::time::Instant::now() < deadline,
                format!("the server reports CA {sha256}"),
            );
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Every device token the server issued (server-side state).
    async fn device_tokens(&self) -> Vec<Value> {
        let (status, body) = self.call(reqwest::Method::GET, "/tokens?kind=device", None).await;
        assert_eq!(status, 200, "list tokens: {body}");
        body["tokens"].as_array().cloned().unwrap_or_default()
    }

    /// Issue a device token for `device` as its owner would.
    async fn issue_for(&self, device: &str) -> String {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/device-tokens",
                Some(json!({"device_id": device, "label": "e2e second device"})),
            )
            .await;
        assert_eq!(status, 201, "issue a device token: {body}");
        body["token"].as_str().expect("token").to_string()
    }
}

// ---------------------------------------------------------------------------
// The real proxy
// ---------------------------------------------------------------------------

struct Proxy {
    child: Option<Child>,
    port: u16,
    work: PathBuf,
    state_dir: PathBuf,
    runs: usize,
    output_paths: Vec<PathBuf>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Proxy {
    async fn start(server: &Server, provider: &Provider, work: &Path, log: &mut TestLog) -> Self {
        let credentials_dir = work.join("proxy-host-credentials");
        std::fs::write(
            work.join("proxy-host-config.toml"),
            format!("[credentials.default-accounts]\nclaude = \"{HOST_CLAUDE_ACCOUNT}\"\n"),
        )
        .expect("credentials config");
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_dir.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        let account = ah_credentials::Account::new(
            HOST_CLAUDE_ACCOUNT.to_string(),
            ah_credentials::AgentSoftware::Claude,
        );
        registry.add_account(account.clone()).await.expect("add account");
        registry.save().await.expect("save registry");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "ANTHROPIC_API_KEY": HOST_CLAUDE_KEY }),
            None,
            None,
        )
        .await
        .expect("write account credentials");
        let service_file = work.join("service-token");
        std::fs::write(&service_file, format!("{}\n", server.service_token)).expect("token file");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let mut proxy = Self {
            child: None,
            port: 0,
            work: work.to_path_buf(),
            state_dir: work.join("proxy-state"),
            runs: 0,
            output_paths: Vec::new(),
        };
        proxy.spawn(server, provider, log).await;
        proxy
    }

    /// Start (or restart, on the same port) `serve-remote`, and wait until the
    /// server reports its CA.
    async fn spawn(&mut self, server: &Server, provider: &Provider, log: &mut TestLog) {
        self.runs += 1;
        let stdout_path = self.work.join(format!("proxy-{}.stdout", self.runs));
        let stderr_path = self.work.join(format!("proxy-{}.stderr", self.runs));
        let child = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .arg("serve-remote")
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .args(["--public-name", PUBLIC_NAME])
            .arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--token-verifier")
            .arg(format!("server:{}", server.url()))
            .arg("--server-service-token-file")
            .arg(self.work.join("service-token"))
            .args(["--token-cache-ttl", "0", "--ca-watch-interval", "1"])
            .arg("--credentials-config")
            .arg(self.work.join("proxy-host-config.toml"))
            .arg("--credentials-dir")
            .arg(self.work.join("proxy-host-credentials"))
            .args([
                "--route",
                &format!("{PROVIDER_HOST}=https://localhost:{}", provider.addr.port()),
            ])
            .arg("--upstream-ca-cert")
            .arg(&provider.ca_path)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("stdout"))
            .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
            .spawn()
            .expect("spawn serve-remote");
        self.child = Some(child);
        self.output_paths.extend([stdout_path.clone(), stderr_path]);
        const MARKER: &str = "serve-remote listening on ";
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        let sha = loop {
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            if let Some(line) = stdout.lines().find(|line| line.contains(MARKER)) {
                log.line(format!("proxy ready: {line}"));
                let rest = &line[line.find(MARKER).expect("marker") + MARKER.len()..];
                let mut parts = rest.split_whitespace();
                let addr: std::net::SocketAddr =
                    parts.next().and_then(|addr| addr.parse().ok()).expect("proxy addr");
                self.port = addr.port();
                break parts
                    .next()
                    .and_then(|field| field.strip_prefix("ca_sha256="))
                    .expect("ca_sha256")
                    .to_string();
            }
            log.check(
                tokio::time::Instant::now() < deadline,
                format!("serve-remote started: {}", self.output()),
            );
            sleep(Duration::from_millis(50)).await;
        };
        server.wait_for_registration(&sha, log).await;
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn url(&self) -> String {
        format!("https://{PUBLIC_NAME}:{}", self.port)
    }

    fn ca_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca.pem")).expect("ca.pem")
    }

    fn sha256(&self) -> String {
        let json: Value = serde_json::from_str(
            &std::fs::read_to_string(self.state_dir.join("ca.json")).expect("ca.json"),
        )
        .expect("ca.json");
        json["sha256"].as_str().expect("sha256").to_string()
    }

    fn rotate_ca(&self, log: &mut TestLog) {
        let output = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .args(["serve-remote", "rotate-ca", "--state-dir"])
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME])
            .output()
            .expect("rotate-ca");
        log.line(format!("rotate-ca: {}", output.status));
        log.check(output.status.success(), "rotate-ca succeeds");
    }

    fn output(&self) -> String {
        self.output_paths
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ---------------------------------------------------------------------------
// Direct clients of the proxy (no relay)
// ---------------------------------------------------------------------------

fn client_config(ca_pem: &str) -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
        roots.add(cert.expect("CA PEM")).expect("root");
    }
    let mut config =
        rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

async fn listener_tls(proxy: &Proxy) -> tokio_rustls::client::TlsStream<TcpStream> {
    let tcp = TcpStream::connect(("127.0.0.1", proxy.port)).await.expect("connect proxy");
    TlsConnector::from(client_config(&proxy.ca_pem()))
        .connect(ServerName::try_from(PUBLIC_NAME).expect("name"), tcp)
        .await
        .expect("TLS to the proxy")
}

/// Read a response head byte by byte (so no tunnel bytes are consumed).
async fn response_head<S: AsyncRead + Unpin>(stream: &mut S) -> String {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, stream.read(&mut byte)).await {
            Ok(Ok(1)) => head.push(byte[0]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&head).into_owned()
}

fn status_of(head: &str) -> u16 {
    head.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0)
}

/// `CONNECT api.anthropic.com:443` straight to the proxy with `auth`; the
/// response head and, on `200`, the tunnel.
async fn direct_connect(
    proxy: &Proxy,
    auth: Option<&str>,
) -> (String, Option<tokio_rustls::client::TlsStream<TcpStream>>) {
    let mut tls = listener_tls(proxy).await;
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    tls.write_all(
        format!("CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\n{auth}\r\n")
            .as_bytes(),
    )
    .await
    .expect("write CONNECT");
    tls.flush().await.expect("flush");
    let head = response_head(&mut tls).await;
    let open = status_of(&head) == 200;
    (head, open.then_some(tls))
}

/// One provider request through an open tunnel, trusting only the proxy CA.
async fn request_through<S: AsyncRead + AsyncWrite + Unpin>(tunnel: S, ca_pem: &str) -> u16 {
    let mut tls = TlsConnector::from(client_config(ca_pem))
        .connect(ServerName::try_from(PROVIDER_HOST).expect("name"), tunnel)
        .await
        .expect("TLS through the tunnel");
    let body = r#"{"probe":true}"#;
    tls.write_all(
        format!(
            "POST /v1/messages HTTP/1.1\r\nHost: {PROVIDER_HOST}\r\nx-api-key: {PLACEHOLDER}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .expect("write request");
    tls.flush().await.expect("flush");
    status_of(&response_head(&mut tls).await)
}

/// Open a capture session for `token` directly.
async fn open_capture_session(proxy: &Proxy, token: &str) -> String {
    let mut tls = listener_tls(proxy).await;
    let body = json!({"ah_session_id": "e2e-second-device", "agent": "claude"}).to_string();
    tls.write_all(
        format!(
            "POST /.well-known/agent-harbor/capture-sessions HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n\
             Proxy-Authorization: Bearer {token}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .expect("write capture-session request");
    tls.flush().await.expect("flush");
    let mut raw = Vec::new();
    let _ = timeout(STEP_TIMEOUT, tls.read_to_end(&mut raw)).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    assert_eq!(status_of(&text), 201, "capture session: {text}");
    let body = text.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or_default();
    let json: Value = serde_json::from_str(body.trim()).expect("capture-session JSON");
    json["capture_session_id"].as_str().expect("id").to_string()
}

fn basic(capture_session_id: &str, token: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{capture_session_id}:{token}"))
    )
}

// ---------------------------------------------------------------------------
// The device: `ah agent start` with the probe agent
// ---------------------------------------------------------------------------

/// One device: an `AH_HOME` whose configuration names the server and the
/// proxy, a home, a working copy, and the state directory `ah` caches the
/// device token and the verified CA in (outside the agent's home).
struct Device {
    dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    work: PathBuf,
    state: PathBuf,
    relay_out: PathBuf,
    launches: usize,
}

impl Device {
    fn new(server: &Server) -> Self {
        let dir = tempfile::tempdir().expect("device dir");
        let root = dir.path().to_path_buf();
        let device = Self {
            ah_home: root.join("ah-home"),
            home: root.join("home"),
            work: root.join("work"),
            state: root.join("state"),
            relay_out: root.join("relay-out"),
            dir,
            launches: 0,
        };
        for path in [&device.ah_home, &device.home, &device.work, &device.state] {
            std::fs::create_dir_all(path).expect("device dir");
        }
        let key_file = root.join("server.apikey");
        std::fs::write(&key_file, &server.owner_key).expect("key file");
        device.write_config(server, None, None);
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=e2e@localhost",
                "-c",
                "user.name=E2E",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status =
                Command::new("git").args(git).current_dir(&device.work).status().expect("git");
            assert!(status.success(), "git {git:?}");
        }
        device
    }

    /// Write `AH_HOME/config.toml`: the server catalog, the enrollment state
    /// directory (this host's device id fallback) and `[llm-proxy]`.
    fn write_config(&self, server: &Server, proxy_url: Option<&str>, pin: Option<&str>) {
        let mut text = format!(
            "[servers.home]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\nenabled = \
             true\n\n[enrollment]\nstate-dir = \"{}\"\n",
            server.url(),
            self.dir.path().join("server.apikey").display(),
            self.dir.path().join("enrollment-state").display()
        );
        if let Some(url) = proxy_url {
            text.push_str(&format!(
                "\n[llm-proxy]\nurl = \"{url}\"\nserver = \"home\"\n"
            ));
            if let Some(pin) = pin {
                text.push_str(&format!("ca-sha256 = \"{pin}\"\n"));
            }
        }
        std::fs::write(self.ah_home.join("config.toml"), text).expect("config");
    }

    /// The device token `ah` cached (owner-only), to prove it is absent
    /// everywhere else.
    fn cached_token(&self) -> Option<String> {
        let mut stack = vec![self.state.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.file_name().is_some_and(|name| name == "device-token.json") {
                    let json: Value =
                        serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
                    return json["token"].as_str().map(str::to_string);
                }
            }
        }
        None
    }

    /// The verified CA `ah` cached, and the cache file's inode.
    fn cached_ca(&self) -> Option<(String, u64)> {
        use std::os::unix::fs::MetadataExt as _;
        let mut stack = vec![self.state.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.file_name().is_some_and(|name| name == "proxy-ca.pem") {
                    let pem = std::fs::read_to_string(&path).ok()?;
                    let sha = llm_api_proxy::remote::ca::inspect(&pem).ok()?.sha256;
                    return Some((sha, std::fs::metadata(&path).ok()?.ino()));
                }
            }
        }
        None
    }
}

/// What one launch did, observed from outside `ah`.
struct Launch {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
    report_path: PathBuf,
    report: Option<Value>,
}

impl Launch {
    fn report(&self) -> &Value {
        self.report.as_ref().unwrap_or(&Value::Null)
    }

    fn describe(&self) -> String {
        format!(
            "exit {}; stderr tail: {}",
            self.status,
            self.stderr
                .chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )
    }
}

/// Options for one launch.
#[derive(Default)]
struct LaunchOptions {
    /// Hold the agent's request until this file exists (and announce the
    /// agent is running in `ready`).
    hold: Option<(PathBuf, PathBuf)>,
    /// Launch through the recorded direct launcher (`ah claude`, with
    /// `--no-monitoring`) writing the AHR recording here, instead of
    /// `ah agent start --no-record`.
    recording: Option<PathBuf>,
}

/// Run `ah agent start --agent claude` on `device` with the probe agent.
async fn launch(
    device: &mut Device,
    provider: &Provider,
    options: LaunchOptions,
    log: &mut TestLog,
) -> Launch {
    device.launches += 1;
    let run = device.launches;
    let report_path = device.dir.path().join(format!("probe-report-{run}.json"));
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let mut hold_args = String::new();
    if let Some((ready, release)) = &options.hold {
        hold_args = format!(
            " --ready-file {} --wait-for {}",
            shell_words::quote(&ready.to_string_lossy()),
            shell_words::quote(&release.to_string_lossy())
        );
    }
    // The stand-in for `claude`, pinned through `AH_CLAUDE_BINARY`.
    let claude = device.dir.path().join(format!("claude-{run}"));
    std::fs::write(
        &claude,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.200 (Claude Code)'; exit 0 ;; esac\n\
             exec {probe} --report {report} --direct-addr 127.0.0.1:{port}{hold_args} -- \"$@\"\n",
            probe = shell_words::quote(&probe.to_string_lossy()),
            report = shell_words::quote(&report_path.to_string_lossy()),
            port = provider.addr.port(),
        ),
    )
    .expect("stand-in claude");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    // Free the launch from the test runner's own session and credentials.
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_", "OPENAI_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY";
        if ambient && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name) {
            command.env_remove(name);
        }
    }
    match &options.recording {
        None => {
            command
                .args([
                    "agent",
                    "start",
                    "--agent",
                    "claude",
                    "--no-record",
                    "--non-interactive",
                    "--working-copy",
                    "in-place",
                    "--cwd",
                ])
                .arg(&device.work)
                .args([
                    "--session-id",
                    &format!("ses-remote-e2e-{run}"),
                    "--prompt",
                    "Say hello.",
                ]);
        }
        Some(recording) => {
            // Remote mode does not depend on monitoring: `--no-monitoring`
            // still routes the agent through the relay.
            command
                .args([
                    "claude",
                    "--non-interactive",
                    "--no-viewer",
                    "--no-monitoring",
                    "--no-sandbox",
                    "--working-copy",
                    "in-place",
                    "--cwd",
                ])
                .arg(&device.work)
                .arg("Say hello.")
                .env("AH_RECORD_OUT_FILE", recording)
                .env("IN_AGENT_SHELL", "review");
        }
    }
    command
        .current_dir(&device.work)
        .env("HOME", &device.home)
        .env("XDG_CONFIG_HOME", device.home.join(".config"))
        .env("XDG_DATA_HOME", device.home.join(".local/share"))
        .env("XDG_CACHE_HOME", device.home.join(".cache"))
        // The device's proxy state (token, verified CA) outside the agent's home.
        .env("XDG_STATE_HOME", &device.state)
        .env("AH_HOME", &device.ah_home)
        .env("AH_CLAUDE_BINARY", &claude)
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy"),
        )
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &device.relay_out)
        // The operator exported a key of their own; remote mode removes it.
        .env("ANTHROPIC_API_KEY", OPERATOR_KEY)
        .env("AH_LOG_LEVEL", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn ah agent start");
    let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ah agent start did not finish (log {})", log.path.display()))
        .expect("wait for ah");
    let report = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let launch = Launch {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        report_path,
        report,
    };
    log.line(format!(
        "launch {run}: {}\nstdout:\n{}\nstderr:\n{}\nreport: {}",
        launch.status,
        launch.stdout,
        launch.stderr,
        {
            // The ancestors' environments are large and not needed here.
            let mut shown = launch.report().clone();
            if let Some(object) = shown.as_object_mut() {
                object.remove("ancestors");
            }
            shown
        }
    ));
    launch
}

/// Every regular file under `dirs`.
fn files_under(dirs: &[&Path]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}

/// Bring up the server, the provider and the proxy, and configure a device
/// for the proxy.
async fn topology(log: &mut TestLog) -> (tempfile::TempDir, Server, Provider, Proxy, Device) {
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let provider = Provider::start(work.path()).await;
    let proxy = Proxy::start(&server, &provider, work.path(), log).await;
    let device = Device::new(&server);
    device.write_config(&server, Some(&proxy.url()), None);
    (work, server, provider, proxy, device)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated() {
    let mut log =
        TestLog::new("e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated");
    let (_work, server, mut provider, proxy, mut device) = topology(&mut log).await;

    // ---- the launch ----
    let run = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        run.status.success(),
        format!("the launch succeeds: {}", run.describe()),
    );
    let report = run.report().clone();
    log.check(
        report["env"].as_object().is_some_and(|env| !env.is_empty()),
        "the probe agent's report is present and non-empty",
    );
    log.check(
        report["request"]["status"] == 200
            && report["request"]["body"]
                .as_str()
                .is_some_and(|body| body.contains(PROVIDER_BODY)),
        format!(
            "the agent's request reached the provider: {}",
            report["request"]
        ),
    );
    log.check(
        report["request"]["route"]
            .as_str()
            .is_some_and(|route| route.starts_with("proxy http://127.0.0.1:")),
        "the agent went through the loopback relay",
    );
    let seen: Vec<Vec<String>> =
        provider.seen().iter().map(|seen| seen.header_values("x-api-key")).collect();
    log.check(
        seen == vec![vec![HOST_CLAUDE_KEY.to_string()]],
        format!("the provider received exactly one request, carrying the proxy-host key: {seen:?}"),
    );
    log.check(provider.accepted() == 1, "exactly one provider connection");

    // ---- the agent holds only the placeholder ----
    let token = device.cached_token().expect("ah cached a device token");
    let env = report["env"].as_object().cloned().unwrap_or_default();
    log.check(
        env.get("ANTHROPIC_API_KEY").and_then(Value::as_str) == Some(PLACEHOLDER),
        "ANTHROPIC_API_KEY is the placeholder",
    );
    for name in ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS {
        if let Some(value) = env.get(*name) {
            log.check(
                value == PLACEHOLDER,
                format!("credential variable {name} holds only the placeholder"),
            );
        }
    }
    let ca_env = env.get("NODE_EXTRA_CA_CERTS").and_then(Value::as_str).unwrap_or_default();
    let trusted = std::fs::read_to_string(ca_env).unwrap_or_default();
    log.check(
        llm_api_proxy::remote::ca::inspect(&trusted).ok().map(|ca| ca.sha256)
            == Some(proxy.sha256()),
        "the agent's trust variable names the verified remote CA",
    );
    let ancestors = report["ancestors"].as_array().cloned().unwrap_or_default();
    log.check(
        ancestors.iter().any(|ancestor| {
            let cmdline = ancestor["cmdline"].to_string();
            cmdline.contains("raw-tls-mitm-launch") && cmdline.contains("--remote-proxy")
        }),
        "the agent runs under the device relay, whose /proc the probe read",
    );
    for (label, secret) in [
        ("the device token", token.as_str()),
        ("the proxy-host key", HOST_CLAUDE_KEY),
        ("the operator's exported key", OPERATOR_KEY),
    ] {
        for (name, value) in &env {
            log.check(
                !value.as_str().unwrap_or_default().contains(secret),
                format!("environment variable {name} does not carry {label}"),
            );
        }
        log.check(
            !report["argv"].to_string().contains(secret),
            format!("the agent's argv does not carry {label}"),
        );
        if secret != OPERATOR_KEY {
            // The relay and `ah` itself, as any process of the same user reads
            // them from /proc. (The operator's key is in `ah`'s environment
            // because the operator exported it there; it is the agent's own
            // environment it must not reach.)
            for ancestor in &ancestors {
                let text = format!("{}{}", ancestor["cmdline"], ancestor["environ"]);
                log.check(
                    !text.contains(secret),
                    format!(
                        "ancestor {} does not carry {label} in its /proc cmdline or environ",
                        ancestor["pid"]
                    ),
                );
            }
        }
        let mut scanned = files_under(&[&device.home, &device.work, &device.relay_out]);
        scanned.push(run.report_path.clone());
        for touched in report["files_read"].as_array().into_iter().flatten() {
            scanned.push(PathBuf::from(touched.as_str().unwrap_or_default()));
        }
        log.check(
            scanned.len() >= 3,
            format!("the file scan covers {} files", scanned.len()),
        );
        for file in &scanned {
            // The probe's report quotes its ancestors' /proc environ, which
            // includes `ah`'s own, where the operator exported their key.
            if secret == OPERATOR_KEY && *file == run.report_path {
                continue;
            }
            let text =
                String::from_utf8_lossy(&std::fs::read(file).unwrap_or_default()).into_owned();
            log.check(
                !text.contains(secret),
                format!("{} does not carry {label}", file.display()),
            );
        }
        log.check(
            !run.stdout.contains(secret) && !run.stderr.contains(secret),
            format!("ah's output does not carry {label}"),
        );
    }
    log.check(
        !proxy.output().contains(&token),
        "the proxy's output does not carry the device token",
    );

    // ---- requests without a token, or with a bogus one, never go upstream ----
    let before = provider.accepted();
    let (head, tunnel) = direct_connect(&proxy, None).await;
    log.check(
        status_of(&head) == 407 && tunnel.is_none(),
        format!("a CONNECT without a token is refused: {head:?}"),
    );
    let (head, tunnel) = direct_connect(
        &proxy,
        Some(&basic(
            "0190f1d2-3a4b-7c5d-8e6f-0123456789ab",
            "ahpx_bogus_e2e_token",
        )),
    )
    .await;
    log.check(
        status_of(&head) == 401 && tunnel.is_none(),
        format!("a CONNECT with a bogus token is refused: {head:?}"),
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == before,
        "the refused requests caused no provider connection",
    );

    // ---- a wrong pin fails the launch before the agent starts ----
    let wrong_pin = "ab".repeat(32);
    log.check(wrong_pin != proxy.sha256(), "the pin is wrong");
    device.write_config(&server, Some(&proxy.url()), Some(&wrong_pin));
    let refused = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        !refused.status.success(),
        format!("the wrong-pin launch fails: {}", refused.describe()),
    );
    log.check(
        refused.stderr.contains(&wrong_pin) && refused.stderr.contains("disagrees"),
        "the diagnostic names the pin that disagrees with the server's report",
    );
    log.check(
        refused.report.is_none() && !refused.report_path.exists(),
        "the agent never started: no probe report",
    );
    log.check(
        provider.accepted() == before,
        "the wrong-pin launch caused no provider request",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_revoked_device_token_rejected_before_upstream_connection() {
    let mut log =
        TestLog::new("e2e_remote_proxy_revoked_device_token_rejected_before_upstream_connection");
    let (_work, server, mut provider, proxy, mut device) = topology(&mut log).await;

    // ---- vacuity guard: a request succeeds before the revocation ----
    let first = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        first.status.success() && first.report()["request"]["status"] == 200,
        format!("the first launch's request succeeds: {}", first.describe()),
    );
    log.check(provider.accepted() == 1, "one provider connection so far");

    // ---- the token is revoked while the next agent is running ----
    let ready = device.dir.path().join("agent-ready");
    let release = device.dir.path().join("agent-release");
    let hold = LaunchOptions {
        hold: Some((ready.clone(), release.clone())),
        ..LaunchOptions::default()
    };
    let held = {
        // Run the launch concurrently; revoke once the agent is up.
        let launch_future = launch(&mut device, &provider, hold, &mut log);
        tokio::pin!(launch_future);
        let deadline = tokio::time::Instant::now() + LAUNCH_DEADLINE;
        loop {
            tokio::select! {
                result = &mut launch_future => break result,
                _ = sleep(Duration::from_millis(50)) => {
                    if ready.exists() && !release.exists() {
                        let tokens = server.device_tokens().await;
                        assert_eq!(tokens.len(), 1, "one device token: {tokens:?}");
                        let id = tokens[0]["token_id"].as_str().expect("token id").to_string();
                        let (status, body) = server
                            .call(reqwest::Method::DELETE, &format!("/tokens/{id}"), None)
                            .await;
                        assert_eq!(status, 200, "revoke: {body}");
                        std::fs::write(&release, b"go").expect("release the agent");
                    }
                    assert!(tokio::time::Instant::now() < deadline, "the held launch finished");
                }
            }
        }
    };
    log.check(
        release.exists(),
        "the token was revoked while the agent ran",
    );
    let request = &held.report()["request"];
    log.check(
        request["status"].is_null()
            && request["error"].as_str().is_some_and(|error| error.contains("401")),
        format!("the request through the relay is refused with 401: {request}"),
    );
    log.check(
        provider.accepted() == 1,
        "the revoked token caused no new provider connection",
    );

    // ---- negative control: a second device's token still works ----
    let second = server.issue_for("5ec0d0de5ec0d0de5ec0d0de5ec0d0de").await;
    let session = open_capture_session(&proxy, &second).await;
    let (head, tunnel) = direct_connect(&proxy, Some(&basic(&session, &second))).await;
    log.check(
        status_of(&head) == 200,
        format!("the second device's CONNECT is served: {head:?}"),
    );
    let status = request_through(tunnel.expect("tunnel"), &proxy.ca_pem()).await;
    log.check(
        status == 200,
        "the second device's request reaches the provider",
    );
    log.check(
        provider.accepted() == 2,
        "the second device's request was the only new connection",
    );
    log.check(
        provider.seen().last().map(|seen| seen.header_values("x-api-key"))
            == Some(vec![HOST_CLAUDE_KEY.to_string()]),
        "the second device's request carried the proxy-host key",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_rotated_ca_picked_up_on_next_launch() {
    let mut log = TestLog::new("e2e_remote_proxy_rotated_ca_picked_up_on_next_launch");
    let (_work, server, provider, mut proxy, mut device) = topology(&mut log).await;

    let first = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        first.status.success() && first.report()["request"]["status"] == 200,
        format!("the first launch succeeds: {}", first.describe()),
    );
    let (old_sha, old_inode) = device.cached_ca().expect("a verified CA is cached");
    log.check(old_sha == proxy.sha256(), "the cache holds the proxy's CA");

    // ---- negative control: without a rotation the cache is reused ----
    let second = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        second.status.success() && second.report()["request"]["status"] == 200,
        format!("the second launch succeeds: {}", second.describe()),
    );
    log.check(
        device.cached_ca() == Some((old_sha.clone(), old_inode)),
        "the second launch reused the cached certificate (same file, same fingerprint)",
    );

    // ---- rotate and restart ----
    proxy.stop();
    proxy.rotate_ca(&mut log);
    proxy.spawn(&server, &provider, &mut log).await;
    let new_sha = proxy.sha256();
    log.check(new_sha != old_sha, "the rotation changed the proxy's CA");

    let third = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        third.status.success() && third.report()["request"]["status"] == 200,
        format!(
            "the agent's TLS through the relay succeeds after the rotation: {}",
            third.describe()
        ),
    );
    let cached = device.cached_ca().map(|(sha, _)| sha);
    log.check(
        cached.as_deref() == Some(new_sha.as_str()),
        format!("the cached fingerprint changed to the new CA: {cached:?}"),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_unreachable_fails_launch_without_fallback() {
    let mut log = TestLog::new("e2e_remote_proxy_unreachable_fails_launch_without_fallback");
    let (_work, _server, provider, mut proxy, mut device) = topology(&mut log).await;

    // ---- vacuity guard: the same launch succeeds with the proxy running ----
    let ok = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        ok.status.success() && ok.report()["request"]["status"] == 200,
        format!(
            "the launch succeeds with the proxy running: {}",
            ok.describe()
        ),
    );
    let before = provider.accepted();
    let token = device.cached_token().expect("cached token");

    proxy.stop();
    let refused = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        !refused.status.success(),
        format!(
            "the launch fails with the proxy stopped: {}",
            refused.describe()
        ),
    );
    log.check(
        refused.stderr.contains(&proxy.url()) && refused.stderr.contains("unreachable"),
        "the diagnostic names the unreachable proxy",
    );
    log.check(
        refused.report.is_none() && !refused.report_path.exists(),
        "the agent never started",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == before,
        "the provider saw no direct request",
    );

    // ---- negative control: the diagnostic carries no secret ----
    for secret in [token.as_str(), HOST_CLAUDE_KEY, OPERATOR_KEY] {
        log.check(
            !refused.stderr.contains(secret) && !refused.stdout.contains(secret),
            "the diagnostic carries no token or key",
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_recorded_launch_records_and_joins_capture_session() {
    use ah_recorder::{AhrEvent, AhrReader};
    use ah_rest_api_contract::types::SessionEvent;

    let mut log =
        TestLog::new("e2e_remote_proxy_recorded_launch_records_and_joins_capture_session");
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let recording = device.dir.path().join("session.ahr");
    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            recording: Some(recording.clone()),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        run.status.success() && run.report()["request"]["status"] == 200,
        format!(
            "the recorded launch's agent reached the provider: {}",
            run.describe()
        ),
    );
    log.check(
        provider.seen().len() == 1
            && provider.seen()[0].header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider saw the one request with the proxy-host key",
    );

    // ---- the recording names the proxy and the capture session ----
    let mut reader = AhrReader::new(&recording).expect("open the recording");
    let events = reader.read_all_events().expect("read the recording");
    let metadata: Vec<Value> = events
        .iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(payload).ok()
            }
            _ => None,
        })
        .filter_map(|event| match event {
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind == b"session_metadata" =>
            {
                orchestration.payload.and_then(|raw| serde_json::from_slice(&raw).ok())
            }
            _ => None,
        })
        .collect();
    log.line(format!("session metadata: {metadata:?}"));
    let llm_proxy = metadata.iter().find_map(|payload| payload.get("llm_proxy").cloned());
    let llm_proxy = llm_proxy.unwrap_or(Value::Null);
    log.check(
        llm_proxy["url"] == proxy.url(),
        format!("session_metadata.llm_proxy names the proxy: {llm_proxy}"),
    );
    let recorded = llm_proxy["capture_session_id"].as_str().unwrap_or_default().to_string();
    log.check(
        !recorded.is_empty(),
        "session_metadata.llm_proxy names a capture session",
    );
    let token = device.cached_token().expect("cached token");
    log.check(
        !llm_proxy.to_string().contains(&token)
            && !String::from_utf8_lossy(&std::fs::read(&recording).unwrap_or_default())
                .contains(&token),
        "the recording never carries the device token",
    );

    // ---- the agent's request went under that very capture session ----
    let sessions: Vec<String> = std::fs::read_dir(proxy.state_dir.join("capture-sessions"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    log.check(
        sessions == vec![recorded.clone()],
        format!("the proxy issued exactly the recorded capture session (the inner launch joined it): {sessions:?}"),
    );
    let served = std::fs::read_to_string(
        proxy.state_dir.join("capture-sessions").join(&recorded).join("requests.jsonl"),
    )
    .unwrap_or_default();
    log.check(
        served.lines().filter(|line| !line.trim().is_empty()).count() == 1,
        "the proxy logged the agent's one request under the recorded capture session",
    );
}

/// A configuration layer the loader drops as invalid
/// (`FileLayerPolicy::IgnoreInvalid`) must not silently turn remote mode off
/// when that layer is the one naming `[llm-proxy]`, and must not break an
/// ordinary launch when it does not name it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_invalid_config_layer_naming_llm_proxy_fails_closed() {
    let mut log =
        TestLog::new("e2e_remote_proxy_invalid_config_layer_naming_llm_proxy_fails_closed");
    let (_work, server, provider, _proxy, mut device) = topology(&mut log).await;
    let config_path = device.ah_home.join("config.toml");

    // ---- vacuity guard: the valid file selects remote mode ----
    let ok = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        ok.status.success()
            && ok.report()["request"]["route"]
                .as_str()
                .is_some_and(|route| route.starts_with("proxy http://127.0.0.1:")),
        format!(
            "the valid configuration launches through the relay: {}",
            ok.describe()
        ),
    );
    let before = provider.accepted();

    // ---- the same file with a syntax error: refused, nothing direct ----
    let valid = std::fs::read_to_string(&config_path).expect("config");
    log.check(valid.contains("[llm-proxy]"), "the file names [llm-proxy]");
    std::fs::write(&config_path, format!("{valid}\n[broken\n")).expect("config");
    let refused = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        !refused.status.success(),
        format!(
            "the launch with an invalid [llm-proxy] layer fails: {}",
            refused.describe()
        ),
    );
    log.check(
        refused.stderr.contains("may set [llm-proxy]")
            && refused.stderr.contains(&config_path.display().to_string()),
        "the diagnostic names the invalid file that may set [llm-proxy]",
    );
    log.check(
        refused.report.is_none() && !refused.report_path.exists(),
        "the agent never started",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == before,
        "the refused launch caused no provider request",
    );

    // ---- negative control: an invalid file without [llm-proxy] launches ----
    device.write_config(&server, None, None);
    let plain = std::fs::read_to_string(&config_path).expect("config");
    std::fs::write(&config_path, format!("{plain}\n[broken\n")).expect("config");
    let ordinary = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    // The probe's own direct request does not trust the simulated provider's
    // throwaway CA, so its exit status reports that failure; what matters is
    // that `ah` started the agent, without a relay.
    log.check(
        ordinary.report.is_some()
            && ordinary.report()["env"].as_object().is_some_and(|env| !env.is_empty()),
        format!(
            "an ordinary launch past an invalid layer still starts the agent: {}",
            ordinary.describe()
        ),
    );
    log.check(
        ordinary.report()["request"]["route"]
            .as_str()
            .is_some_and(|route| route.starts_with("direct 127.0.0.1:"))
            && ordinary.report()["env"].get("HTTPS_PROXY").is_none(),
        format!(
            "the ordinary launch is not routed through a relay: {}",
            ordinary.report()["request"]["route"]
        ),
    );
    log.check(
        !ordinary.stderr.contains("may set [llm-proxy]"),
        "the ordinary launch is not refused",
    );
}
