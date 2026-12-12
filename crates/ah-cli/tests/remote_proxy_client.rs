// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! `RemoteProxyClient` (remote LLM proxy milestone M4,
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`; decisions Q13,
//! Q14, Q15): the device's CA verification, CA cache, device-token cache and
//! capture-session request against the real server and the real proxy.
//!
//! # Mocks
//!
//! - **None for the server.** The real `ah-rest-server` runs in-process on a
//!   loopback port (`RestHarness`, real database, an owner API key). The
//!   client reaches it through the real shared server resolution
//!   (`server_access`, a `[servers.home]` catalog entry with an
//!   `api_key_file`). Tokens are issued, revoked and listed, and the proxy's
//!   registration is pushed, over real HTTP.
//! - **None for the proxy.** The real `llm-api-proxy serve-remote` binary runs
//!   as a separate process on loopback with the server's introspection
//!   verifier (`--token-verifier server:<URL>`, TTL 0) and pushes its CA
//!   fingerprint to the server itself. Its credential registry is a temporary
//!   one holding one fake key.
//! - **Recording relay** (`RecordingRelay`): the request count and headers the
//!   proxy receives are observed *outside* the client, by a loopback relay
//!   between the client and the real proxy. The proxy speaks TLS only, so the
//!   relay terminates TLS with a leaf it issues from the test's own throwaway
//!   proxy CA (read from the proxy's temporary state directory), records each
//!   request head, and forwards the bytes unchanged to the real proxy over
//!   TLS. It never answers on its own; it is a transparent forwarder, not a
//!   stand-in for the proxy (the same role as M3's `CountingRelay`).
//! - **Hostile proxy stand-in** (`HostileProxy`), only in
//!   `remote_proxy_ca_refuses_unconstrained_ca_even_when_fingerprint_matches`:
//!   a loopback TLS listener that serves an *unconstrained* throwaway CA at
//!   the well-known path. The real `serve-remote` cannot be made to serve
//!   such a CA: it only serves the CA its state directory holds, and the
//!   loader (`CaStateDir::load` in `crates/llm-api-proxy/src/remote/state.rs`)
//!   refuses any CA that fails `require_name_constrained`, so a proxy that
//!   serves one is by definition not the real one. The stand-in models exactly that
//!   attacker; the server report it is checked against is real.
//! - **Late forwarder** (`LateForwarder`), in the decision Q103 tests: a
//!   loopback TCP port that refuses connections for a set time and then
//!   forwards each connection's bytes, unchanged both ways, to the real
//!   server or the real proxy. It models a server or proxy being restarted,
//!   which the real binaries cannot be made to do on cue without losing
//!   their state; it never answers on its own.
//! - **Untrusted TLS listener**, only in
//!   `remote_proxy_launch_does_not_retry_tls_failures_or_answers`: a loopback
//!   listener presenting a `localhost` leaf of a throwaway CA, so the
//!   device's handshake fails certificate verification. The real proxy only
//!   presents leaves of its own CA, which the device trusts, so a listener
//!   the device must refuse is by definition not the real proxy.
//!
//! Each test logs to its own file and prints the path only on failure.

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::connect_retry::{self, ConnectRetry};
use ah_cli::llm_proxy_client::{
    CA_CACHE_FILE, CaptureSessionParams, DeviceTokenStore, RemoteProxyClient,
    RemoteProxyClientError, ReplacedToken, TOKEN_CACHE_FILE, TokenRefusal,
};
use ah_cli::rest_cli::RestTargetArgs;
use ah_cli::server_access::ServerAccessContext;
use ah_config_types::llm_proxy::{LlmProxyUrl, RemoteLlmProxy};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use llm_api_proxy::mitm::{generate_ca, issue_server_certificate};
use llm_api_proxy::remote::ca::{self, CaError, PublicName};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;
use tokio_rustls::rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName,
};
use tokio_rustls::rustls::{self, crypto::aws_lc_rs};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const PUBLIC_NAME: &str = "localhost";
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// The fake key of the proxy host's default Claude account.
const HOST_CLAUDE_KEY: &str = "sk-ant-api03-fake-remote-proxy-client-key";
const HOST_CLAUDE_ACCOUNT: &str = "host-claude";

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-remote-proxy-client-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

// ---------------------------------------------------------------------------
// The real server
// ---------------------------------------------------------------------------

struct Server {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
    service_token: String,
    /// The `[servers.home]` catalog the client resolves the server through.
    access: ServerAccessContext,
    _dir: tempfile::TempDir,
}

impl Server {
    async fn start() -> Self {
        Self::start_on("127.0.0.1:0".parse().expect("bind addr"), false).await
    }

    /// The server listening on `bind_addr`, with `[llm-proxy]
    /// allow-plain-http` set to `allow_plain_http`. The `home` catalog entry
    /// names it by the bound address, so a non-loopback bind gives the client
    /// a non-loopback `http://` server URL. The proxy service token is minted
    /// only where the server issues it (loopback, or plain HTTP allowed).
    async fn start_on(bind_addr: std::net::SocketAddr, allow_plain_http: bool) -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr,
            llm_proxy_allow_plain_http: allow_plain_http,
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
        let dir = tempfile::tempdir().expect("server dir");
        let key_file = dir.path().join("server.apikey");
        std::fs::write(&key_file, &owner_key).expect("key file");
        let catalog = dir.path().join("config.toml");
        std::fs::write(
            &catalog,
            format!(
                "[servers.home]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\nenabled = true\n",
                harness.rest_url,
                key_file.display()
            ),
        )
        .expect("catalog");
        let mut server = Self {
            harness,
            http: reqwest::Client::builder().no_proxy().build().expect("http"),
            owner_key,
            service_token: String::new(),
            access: ServerAccessContext {
                user_config_path: catalog,
                credentials_dir: None,
                catalog_read: ah_cli::server_catalog::CatalogRead::MigrateInlineKeys,
            },
            _dir: dir,
        };
        if bind_addr.ip().is_loopback() || allow_plain_http {
            let (status, body) = server
                .call(
                    reqwest::Method::POST,
                    "/service-tokens",
                    Some(json!({"name": "test-proxy"})),
                )
                .await;
            assert_eq!(status, 201, "mint service token: {body}");
            server.service_token = body["token"].as_str().expect("token").to_string();
        }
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

    async fn registration(&self) -> Option<Value> {
        let (status, body) = self.call(reqwest::Method::GET, "/registration", None).await;
        (status == 200).then_some(body)
    }

    /// Wait until the server reports `sha256` (the proxy pushes it itself).
    async fn wait_for_registration(&self, sha256: &str, log: &mut TestLog) {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            if let Some(registration) = self.registration().await {
                if registration["sha256"] == sha256 {
                    log.line(format!("registration: {registration}"));
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server never reported CA {sha256}"
            );
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Push a registration as a proxy does (`PUT /registration` with the
    /// service token): the CA metadata in `ca_json`, with `sha256` replaced.
    async fn push_registration(&self, url: &str, ca_json: &Value, sha256: &str) {
        let response = self
            .http
            .put(format!("{}/api/v1/llm-proxy/registration", self.url()))
            .header("authorization", format!("Bearer {}", self.service_token))
            .json(&json!({
                "url": url,
                "sha256": sha256,
                "not_after": ca_json["not_after"],
                "rotated_at": ca_json["rotated_at"],
                "name_constraints": ca_json["name_constraints"],
            }))
            .send()
            .await
            .expect("push registration");
        assert_eq!(response.status().as_u16(), 200, "push registration");
    }

    /// How many device tokens the server has issued for `device`
    /// (server-side state, observed outside the client).
    async fn issued_for(&self, device: &str) -> usize {
        let (status, body) = self
            .call(
                reqwest::Method::GET,
                &format!("/tokens?kind=device&device_id={device}"),
                None,
            )
            .await;
        assert_eq!(status, 200, "list tokens: {body}");
        body["tokens"].as_array().expect("tokens").len()
    }

    async fn tokens_for(&self, device: &str) -> Vec<Value> {
        let (_, body) = self
            .call(
                reqwest::Method::GET,
                &format!("/tokens?kind=device&device_id={device}"),
                None,
            )
            .await;
        body["tokens"].as_array().expect("tokens").clone()
    }
}

// ---------------------------------------------------------------------------
// The real proxy
// ---------------------------------------------------------------------------

struct Proxy {
    child: Child,
    addr: std::net::SocketAddr,
    state_dir: PathBuf,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Proxy {
    /// Start `serve-remote` verifying tokens with `server` and wait until the
    /// server reports its CA.
    async fn start(server: &Server, log: &mut TestLog) -> Self {
        Self::start_with_names(server, log, &[PUBLIC_NAME]).await
    }

    /// [`Self::start`] with these `--public-name` values (the first one is
    /// the advertised host).
    async fn start_with_names(server: &Server, log: &mut TestLog, public_names: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("proxy dir");
        let work = dir.path();
        let state_dir = work.join("state");
        let credentials_dir = work.join("proxy-host-credentials");
        let credentials_config = work.join("proxy-host-config.toml");
        std::fs::write(
            &credentials_config,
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
        std::fs::write(&service_file, format!("{}\n", server.service_token))
            .expect("service token file");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let stdout_path = work.join("proxy.stdout");
        let stderr_path = work.join("proxy.stderr");
        let child = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .arg("serve-remote")
            // The key stays in ca-key.pem (debug builds only): a test never
            // touches the login Keychain or the Secret Service (RLP-AREQ3).
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["--listen", "127.0.0.1:0"])
            .args(public_names.iter().flat_map(|name| ["--public-name", name]))
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("--token-verifier")
            .arg(format!("server:{}", server.url()))
            .arg("--server-service-token-file")
            .arg(&service_file)
            .args(["--token-cache-ttl", "0", "--ca-watch-interval", "1"])
            .arg("--credentials-config")
            .arg(&credentials_config)
            .arg("--credentials-dir")
            .arg(&credentials_dir)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("stdout"))
            .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
            .spawn()
            .expect("spawn serve-remote");
        let mut proxy = Self {
            child,
            addr: "127.0.0.1:1".parse().expect("placeholder"),
            state_dir,
            stdout_path,
            stderr_path,
            _dir: dir,
        };
        const MARKER: &str = "serve-remote listening on ";
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        let sha = loop {
            let stdout = std::fs::read_to_string(&proxy.stdout_path).unwrap_or_default();
            if let Some(line) = stdout.lines().find(|line| line.contains(MARKER)) {
                log.line(format!("proxy ready: {line}"));
                let rest = &line[line.find(MARKER).expect("marker") + MARKER.len()..];
                let mut parts = rest.split_whitespace();
                proxy.addr = parts.next().and_then(|addr| addr.parse().ok()).expect("proxy addr");
                break parts
                    .next()
                    .and_then(|field| field.strip_prefix("ca_sha256="))
                    .expect("ca_sha256")
                    .to_string();
            }
            if let Ok(Some(status)) = proxy.child.try_wait() {
                panic!(
                    "serve-remote exited before it was ready ({status}): {}",
                    proxy.output()
                );
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "serve-remote did not start"
            );
            sleep(Duration::from_millis(50)).await;
        };
        server.wait_for_registration(&sha, log).await;
        proxy
    }

    fn url(&self) -> String {
        format!("https://{PUBLIC_NAME}:{}", self.addr.port())
    }

    fn ca_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca.pem")).expect("ca.pem")
    }

    fn ca_json(&self) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.state_dir.join("ca.json")).expect("ca.json"),
        )
        .expect("ca.json JSON")
    }

    fn sha256(&self) -> String {
        self.ca_json()["sha256"].as_str().expect("sha256").to_string()
    }

    fn rotate_ca(&self, log: &mut TestLog) {
        let output = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["serve-remote", "rotate-ca", "--state-dir"])
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME])
            .reliable_output()
            .expect("rotate-ca");
        log.line(format!(
            "rotate-ca: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(output.status.success(), "rotate-ca failed");
    }

    fn output(&self) -> String {
        format!(
            "{}\n{}",
            std::fs::read_to_string(&self.stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
        )
    }
}

// ---------------------------------------------------------------------------
// Client construction
// ---------------------------------------------------------------------------

fn device_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A client (a fresh instance per "launch", as a new `ah` process would be)
/// for the proxy at `proxy_url`, vouched for by `server`, caching in
/// `state_dir`.
fn client(
    server: &Server,
    proxy_url: &str,
    pin: Option<&str>,
    device: &str,
    state_dir: &Path,
) -> RemoteProxyClient {
    let target = RestTargetArgs::default()
        .client_for_server_in("home", &server.access)
        .expect("resolve the server through the catalog");
    RemoteProxyClient::new(
        RemoteLlmProxy {
            url: LlmProxyUrl::parse(proxy_url).expect("proxy url"),
            server: Some("home".to_string()),
            ca_sha256: pin.map(str::to_string),
        },
        server.url(),
        target,
        device.to_string(),
        state_dir,
    )
}

fn params() -> CaptureSessionParams {
    CaptureSessionParams {
        ah_session_id: "remote-proxy-client-test".to_string(),
        agent: "claude".to_string(),
        account: None,
        associated_account: None,
        llm_policy: None,
        continues_native_session: None,
        forked_from: None,
        manager_feed: None,
        selection_strategy: None,
        prefix_normalization: None,
    }
}

/// The fingerprint of a fresh throwaway CA (an attacker's).
fn throwaway_fingerprint() -> String {
    let other = generate_ca("agent-harbor-test-other-ca").expect("throwaway CA");
    ca::fingerprint(&other.cert_der)
}

/// Every file name in `dir` (empty when it does not exist).
fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// TLS helpers, the recording relay and the hostile stand-in
// ---------------------------------------------------------------------------

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

/// A TLS acceptor presenting a `localhost` leaf issued by `ca_cert_pem` /
/// `ca_key_pem`.
fn acceptor(ca_cert_pem: &str, ca_key_pem: &str, ca_der: &[u8]) -> TlsAcceptor {
    let leaf = issue_server_certificate(ca_cert_pem, ca_key_pem, &[PUBLIC_NAME.to_string()])
        .expect("leaf");
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca_der.to_vec()),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("TLS config");
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsAcceptor::from(Arc::new(config))
}

/// Read one HTTP/1.1 request (head and `content-length` body) as raw bytes,
/// returning `(head, raw)`.
async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> Option<(String, Vec<u8>)> {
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
    while buffer.len() < head_end + 4 + length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Some((head, buffer))
}

/// One request head as the relay saw it on its way to the proxy.
#[derive(Debug, Clone)]
struct Recorded {
    head: String,
}

impl Recorded {
    fn target(&self) -> &str {
        self.head.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("")
    }

    fn header_values(&self, name: &str) -> Vec<String> {
        self.head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(header, _)| header.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
            .collect()
    }

    fn is_ca_fetch(&self) -> bool {
        self.target().starts_with("/.well-known/agent-harbor/proxy-ca")
    }
}

/// The transparent recording relay (module documentation, "Mocks").
struct RecordingRelay {
    port: u16,
    records: Arc<Mutex<Vec<Recorded>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RecordingRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl RecordingRelay {
    async fn start(proxy: &Proxy) -> Self {
        let ca_pem = proxy.ca_pem();
        let key_pem =
            std::fs::read_to_string(proxy.state_dir.join("ca-key.pem")).expect("ca-key.pem");
        let ca_der = ca::inspect(&ca_pem).expect("proxy CA").cert_der;
        let acceptor = acceptor(&ca_pem, &key_pem, &ca_der);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
        let port = listener.local_addr().expect("relay addr").port();
        let records = Arc::new(Mutex::new(Vec::new()));
        let sink = records.clone();
        let upstream = proxy.addr;
        let upstream_ca = proxy.state_dir.join("ca.pem");
        let task = tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let sink = sink.clone();
                let upstream_ca = upstream_ca.clone();
                tokio::spawn(async move {
                    let Ok(mut client) = acceptor.accept(client).await else {
                        return;
                    };
                    let Some((head, raw)) = read_request(&mut client).await else {
                        return;
                    };
                    sink.lock().expect("records").push(Recorded { head });
                    // Forward unchanged to the real proxy, trusting its
                    // current CA (read per connection: it rotates).
                    let Ok(ca_pem) = std::fs::read_to_string(&upstream_ca) else {
                        return;
                    };
                    let mut roots = rustls::RootCertStore::empty();
                    for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()).flatten() {
                        let _ = roots.add(cert);
                    }
                    let mut config = rustls::ClientConfig::builder_with_provider(provider())
                        .with_safe_default_protocol_versions()
                        .expect("TLS versions")
                        .with_root_certificates(roots)
                        .with_no_client_auth();
                    config.alpn_protocols = vec![b"http/1.1".to_vec()];
                    let Ok(tcp) = TcpStream::connect(upstream).await else {
                        return;
                    };
                    let Ok(mut server) = TlsConnector::from(Arc::new(config))
                        .connect(ServerName::try_from(PUBLIC_NAME).expect("name"), tcp)
                        .await
                    else {
                        return;
                    };
                    if server.write_all(&raw).await.is_err() {
                        return;
                    }
                    let mut response = Vec::new();
                    let _ = server.read_to_end(&mut response).await;
                    let _ = client.write_all(&response).await;
                    let _ = client.shutdown().await;
                });
            }
        });
        Self {
            port,
            records,
            task,
        }
    }

    fn url(&self) -> String {
        format!("https://{PUBLIC_NAME}:{}", self.port)
    }

    fn records(&self) -> Vec<Recorded> {
        self.records.lock().expect("records").clone()
    }

    fn ca_fetches(&self) -> usize {
        self.records().iter().filter(|record| record.is_ca_fetch()).count()
    }
}

/// The hostile proxy stand-in (module documentation, "Mocks"): serves
/// `served_pem` at the well-known CA path over TLS on loopback.
struct HostileProxy {
    port: u16,
    served_pem: Arc<Mutex<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for HostileProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HostileProxy {
    async fn start(served_pem: &str) -> Self {
        // Its own listener certificate: the CA fetch does not authenticate
        // the listener, so any certificate completes the handshake.
        let listener_ca = generate_ca("agent-harbor-test-hostile-listener").expect("listener CA");
        let acceptor = acceptor(
            &listener_ca.cert_pem,
            &listener_ca.key_pem,
            &listener_ca.cert_der,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hostile proxy");
        let port = listener.local_addr().expect("addr").port();
        let served = Arc::new(Mutex::new(served_pem.to_string()));
        let body_source = served.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let body_source = body_source.clone();
                tokio::spawn(async move {
                    let Ok(mut client) = acceptor.accept(client).await else {
                        return;
                    };
                    let Some((head, _)) = read_request(&mut client).await else {
                        return;
                    };
                    let response = if head
                        .starts_with("GET /.well-known/agent-harbor/proxy-ca.pem ")
                    {
                        let body = body_source.lock().expect("pem").clone();
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/x-pem-file\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_string()
                    };
                    let _ = client.write_all(response.as_bytes()).await;
                    let _ = client.shutdown().await;
                });
            }
        });
        Self {
            port,
            served_pem: served,
            task,
        }
    }

    fn url(&self) -> String {
        format!("https://{PUBLIC_NAME}:{}", self.port)
    }

    fn serve(&self, pem: &str) {
        *self.served_pem.lock().expect("pem") = pem.to_string();
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_fetch_fails_closed_on_fingerprint_mismatch() {
    let mut log = TestLog::new("remote_proxy_ca_fetch_fails_closed_on_fingerprint_mismatch");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let state = tempfile::tempdir().expect("client state");
    let device = device_id();

    // Vacuity guard: the matching case succeeds and populates the cache.
    let first = client(&server, &proxy.url(), None, &device, state.path());
    let verified = first.verified_ca().await.expect("the matching CA is accepted");
    log.line(format!(
        "verified: {} fetched={}",
        verified.sha256, verified.fetched
    ));
    assert!(verified.fetched, "the first call fetches");
    assert_eq!(verified.sha256, proxy.sha256());
    let cache = first.ca_cache_path();
    assert_eq!(
        std::fs::read_to_string(&cache).expect("cache"),
        proxy.ca_pem()
    );
    let cached_bytes = std::fs::read(&cache).expect("cache bytes");
    let cached_mtime = std::fs::metadata(&cache).expect("stat").modified().expect("mtime");
    let cache_files = files_in(first.cache_dir());

    // The server now reports another CA's fingerprint, while the proxy keeps
    // serving its own: the served certificate no longer matches the report.
    let tampered = throwaway_fingerprint();
    server.push_registration(&proxy.url(), &proxy.ca_json(), &tampered).await;
    let second = client(&server, &proxy.url(), None, &device, state.path());
    let error = second.verified_ca().await.expect_err("a mismatch fails closed");
    log.line(format!("mismatch: {error}"));
    match &error {
        RemoteProxyClientError::FingerprintMismatch {
            served, reported, ..
        } => {
            assert_eq!(
                served,
                &proxy.sha256(),
                "the served fingerprint is the proxy's"
            );
            assert_eq!(reported, &tampered);
        }
        other => panic!("expected FingerprintMismatch, got {other:?}"),
    }
    // Nothing was written: same bytes, same mtime, no new (temporary) file.
    assert_eq!(std::fs::read(&cache).expect("cache bytes"), cached_bytes);
    assert_eq!(
        std::fs::metadata(&cache).expect("stat").modified().expect("mtime"),
        cached_mtime
    );
    assert_eq!(files_in(second.cache_dir()), cache_files);

    // A device with no cache yet: the failure creates no cached certificate.
    let fresh_state = tempfile::tempdir().expect("fresh state");
    let fresh = client(&server, &proxy.url(), None, &device, fresh_state.path());
    assert!(matches!(
        fresh.verified_ca().await,
        Err(RemoteProxyClientError::FingerprintMismatch { .. })
    ));
    assert!(
        !fresh.ca_cache_path().exists(),
        "a failed verification never writes the cache"
    );

    // Negative control: the honest report is accepted again.
    server.push_registration(&proxy.url(), &proxy.ca_json(), &proxy.sha256()).await;
    let third = client(&server, &proxy.url(), None, &device, state.path());
    let again = third.verified_ca().await.expect("the matching CA is accepted");
    assert_eq!(again.sha256, proxy.sha256());
    let fresh_ok = client(&server, &proxy.url(), None, &device, fresh_state.path());
    assert!(fresh_ok.verified_ca().await.expect("accepted").fetched);
    assert_eq!(
        std::fs::read_to_string(fresh_ok.ca_cache_path()).expect("cache"),
        proxy.ca_pem()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_pin_must_agree_with_server_report() {
    let mut log = TestLog::new("remote_proxy_ca_pin_must_agree_with_server_report");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let device = device_id();
    let real = proxy.sha256();

    // Vacuity guard: a pin equal to both the report and the served CA.
    let state = tempfile::tempdir().expect("state");
    let pinned = client(&server, &proxy.url(), Some(&real), &device, state.path());
    assert_eq!(pinned.verified_ca().await.expect("pin agrees").sha256, real);

    // The report disagrees with the pin, while the pin matches the served
    // certificate: refused, from the cache and from a fresh state alike.
    let tampered = throwaway_fingerprint();
    server.push_registration(&proxy.url(), &proxy.ca_json(), &tampered).await;
    let fresh = tempfile::tempdir().expect("fresh");
    for dir in [state.path(), fresh.path()] {
        let pinned = client(&server, &proxy.url(), Some(&real), &device, dir);
        let error = pinned.verified_ca().await.expect_err("the disagreement fails closed");
        log.line(format!("pin vs report: {error}"));
        match error {
            RemoteProxyClientError::PinDisagreesWithReport {
                pinned: pin,
                reported,
            } => {
                assert_eq!(pin, real);
                assert_eq!(reported, tampered);
            }
            other => panic!("expected PinDisagreesWithReport, got {other:?}"),
        }
    }

    // A pin that disagrees with an honest report is refused too.
    server.push_registration(&proxy.url(), &proxy.ca_json(), &real).await;
    let wrong_pin = throwaway_fingerprint();
    let mispinned = client(
        &server,
        &proxy.url(),
        Some(&wrong_pin),
        &device,
        state.path(),
    );
    assert!(matches!(
        mispinned.verified_ca().await,
        Err(RemoteProxyClientError::PinDisagreesWithReport { .. })
    ));

    // Negative control: without a pin, the server report alone is used.
    let unpinned_state = tempfile::tempdir().expect("state");
    let unpinned = client(&server, &proxy.url(), None, &device, unpinned_state.path());
    let verified = unpinned.verified_ca().await.expect("the report alone");
    assert_eq!(verified.sha256, real);
    assert!(verified.fetched);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_refuses_unconstrained_ca_even_when_fingerprint_matches() {
    let mut log =
        TestLog::new("remote_proxy_ca_refuses_unconstrained_ca_even_when_fingerprint_matches");
    let server = Server::start().await;
    let device = device_id();
    // An unconstrained throwaway CA (no name-constraints extension).
    let unconstrained = generate_ca("agent-harbor-test-unconstrained-ca").expect("CA");
    let hostile = HostileProxy::start(&unconstrained.cert_pem).await;
    let sha = ca::fingerprint(&unconstrained.cert_der);
    let metadata = json!({
        "not_after": "2036-01-01T00:00:00Z",
        "rotated_at": "2026-10-18T00:00:00Z",
        "name_constraints": {"permitted_dns": ["api.anthropic.com"]},
    });
    server.push_registration(&hostile.url(), &metadata, &sha).await;

    // Vacuity guard: the served certificate's fingerprint equals the report,
    // so a refusal can only come from the constraint check.
    let served = ca::inspect(&unconstrained.cert_pem).expect("served CA");
    let reported = server.registration().await.expect("registration");
    assert_eq!(served.sha256, sha);
    assert_eq!(reported["sha256"], sha.as_str());

    let state = tempfile::tempdir().expect("state");
    let refused = client(&server, &hostile.url(), None, &device, state.path());
    let error = refused.verified_ca().await.expect_err("an unconstrained CA is refused");
    log.line(format!("unconstrained: {error}"));
    assert!(
        matches!(
            error,
            RemoteProxyClientError::UnconstrainedCa(CaError::Unconstrained)
        ),
        "expected the unconstrained-CA error, got {error:?}"
    );
    assert!(!refused.ca_cache_path().exists(), "nothing is cached");

    // Negative control: a constrained CA with a matching report is accepted.
    let constrained = ca::generate(
        "agent-harbor-test-constrained-ca",
        &[PUBLIC_NAME.parse::<PublicName>().expect("public name")],
    )
    .expect("constrained CA");
    hostile.serve(&constrained.cert_pem);
    let constrained_sha = ca::fingerprint(&constrained.cert_der);
    server.push_registration(&hostile.url(), &metadata, &constrained_sha).await;
    let accepted = client(&server, &hostile.url(), None, &device, state.path());
    let verified = accepted.verified_ca().await.expect("a constrained CA is accepted");
    assert_eq!(verified.sha256, constrained_sha);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_cache_refetches_after_rotation() {
    let mut log = TestLog::new("remote_proxy_ca_cache_refetches_after_rotation");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let relay = RecordingRelay::start(&proxy).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    let before = proxy.sha256();

    // Phase 1: an empty cache is filled by one fetch.
    let verified = client(&server, &relay.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect("verified");
    assert!(verified.fetched);
    assert_eq!(verified.sha256, before);
    assert_eq!(relay.ca_fetches(), 1, "phase 1: one well-known request");

    // Phase 2 (negative control): an unchanged report uses the cache.
    for _ in 0..2 {
        let verified = client(&server, &relay.url(), None, &device, state.path())
            .verified_ca()
            .await
            .expect("verified");
        assert!(!verified.fetched);
        assert_eq!(verified.sha256, before);
    }
    log.line(format!("after phase 2: {} CA fetches", relay.ca_fetches()));
    assert_eq!(relay.ca_fetches(), 1, "phase 2: no well-known request");

    // Rotation: the running proxy reloads and pushes the new fingerprint.
    proxy.rotate_ca(&mut log);
    let after = proxy.sha256();
    assert_ne!(after, before);
    server.wait_for_registration(&after, &mut log).await;

    // Phase 3: the next call refetches and caches the new certificate.
    let rotated_client = client(&server, &relay.url(), None, &device, state.path());
    let verified = rotated_client.verified_ca().await.expect("verified after rotation");
    assert!(verified.fetched);
    assert_eq!(verified.sha256, after);
    assert_eq!(
        std::fs::read_to_string(rotated_client.ca_cache_path()).expect("cache"),
        proxy.ca_pem(),
        "the cache holds the new certificate"
    );
    assert_eq!(
        relay.ca_fetches(),
        2,
        "phase 3: one more well-known request"
    );

    // Phase 4: the new certificate is served from the cache.
    let verified = client(&server, &relay.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect("verified");
    assert!(!verified.fetched);
    assert_eq!(relay.ca_fetches(), 2, "phase 4: no well-known request");
}

/// A capture session the proxy refuses as invalid says which field and why,
/// not only the code (issue
/// `2026-11-14-a-launch-with-the-account-label-ah-accounts-list-prints-fails-with-an-opaque-remote-proxy-400`:
/// an `<agent>:<name>` account reached the launch's operator as a bare
/// `remote_proxy_invalid_capture_session_request`). The real proxy refuses;
/// the error the launch prints is what is checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_invalid_capture_session_refusal_says_why() {
    let mut log = TestLog::new("remote_proxy_invalid_capture_session_refusal_says_why");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    let launch = client(&server, &proxy.url(), None, &device, state.path());

    let labelled = CaptureSessionParams {
        account: Some(format!("claude:{HOST_CLAUDE_ACCOUNT}")),
        ..params()
    };
    let error = launch.prepare(&labelled).await.expect_err("the proxy refuses the label");
    let shown = error.to_string();
    log.line(format!("refusal: {shown}"));
    assert!(
        shown.contains("remote_proxy_invalid_capture_session_request")
            && shown.contains("invalid account")
            && shown.contains("bare account name"),
        "the refusal names the code, the field and the accepted form: {shown}"
    );

    // Negative control: the bare name is served, by the same client.
    let bare = CaptureSessionParams {
        account: Some(HOST_CLAUDE_ACCOUNT.to_string()),
        ..params()
    };
    launch.prepare(&bare).await.expect("the bare name is served");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_fetch_never_sends_device_token() {
    let mut log = TestLog::new("remote_proxy_ca_fetch_never_sends_device_token");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let relay = RecordingRelay::start(&proxy).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");

    // A token exists before the fetch (cached by a first launch), so a
    // client that leaked it into the CA fetch would have it to leak.
    let first = client(&server, &relay.url(), None, &device, state.path());
    let prepared = first.prepare(&params()).await.expect("first launch");
    let token = prepared.token.expose().to_string();
    assert!(token.starts_with("ahpx_"));
    // Force a refetch while the token is cached: drop the cached
    // certificate (not the token) and launch again.
    std::fs::remove_file(first.ca_cache_path()).expect("drop the cached CA");
    assert!(first.token_cache_path().exists(), "the token stays cached");
    let second = client(&server, &relay.url(), None, &device, state.path());
    let relaunched = second.prepare(&params()).await.expect("second launch");
    assert!(
        relaunched.ca.fetched,
        "the second launch fetched the CA again"
    );
    assert_eq!(relaunched.token, prepared.token, "with the cached token");

    let records = relay.records();
    for record in &records {
        log.line(format!(
            "relayed: {}",
            record.head.lines().next().unwrap_or("")
        ));
    }
    let fetches: Vec<&Recorded> = records.iter().filter(|record| record.is_ca_fetch()).collect();
    // Vacuity guard: the recorded well-known list is non-empty (both
    // launches fetched).
    assert_eq!(fetches.len(), 2, "two CA fetches recorded");
    for fetch in &fetches {
        for header in ["proxy-authorization", "authorization", "cookie"] {
            assert!(
                fetch.header_values(header).is_empty(),
                "the CA fetch carried {header}"
            );
        }
        assert!(
            !fetch.target().contains('?'),
            "the CA fetch carried a query"
        );
        assert!(
            !fetch.head.contains(&token),
            "the CA fetch carried the token"
        );
    }

    // Negative control: the capture-session request does carry the token.
    let capture: Vec<&Recorded> = records
        .iter()
        .filter(|record| record.target() == "/.well-known/agent-harbor/capture-sessions")
        .collect();
    assert_eq!(
        capture.len(),
        2,
        "both capture-session requests were relayed"
    );
    for request in capture {
        assert_eq!(
            request.header_values("proxy-authorization"),
            vec![format!("Bearer {token}")]
        );
    }
    assert!(
        !proxy.output().contains(&token),
        "the token appeared in the proxy output"
    );
}

/// The device token store a launch of `device` against `server` reads (the
/// same server URL key and state directory as [`client`]), as
/// `ah servers proxy register` opens it.
fn token_store(server: &Server, device: &str, state_dir: &Path) -> DeviceTokenStore {
    let target = RestTargetArgs::default()
        .client_for_server_in("home", &server.access)
        .expect("resolve the server through the catalog");
    DeviceTokenStore::new(server.url(), target, device.to_string(), state_dir)
}

/// The `Proxy-Authorization` values of the capture-session requests the
/// recording relay forwarded to the proxy.
fn capture_session_credentials(relay: &RecordingRelay) -> Vec<String> {
    relay
        .records()
        .iter()
        .filter(|record| record.target().starts_with("/.well-known/agent-harbor/capture-sessions"))
        .flat_map(|record| record.header_values("proxy-authorization"))
        .collect()
}

/// A non-loopback address of this host (the source address of a route to a
/// documentation address; nothing is sent), or `None` when there is none.
fn non_loopback_local_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_token_store_is_owner_only_and_revocation_holds() {
    let mut log = TestLog::new("remote_proxy_token_store_is_owner_only_and_revocation_holds");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    let launch = || client(&server, &proxy.url(), None, &device, state.path());

    // Launch 1 finds an empty store, registers the device and stores the
    // token owner-only.
    let first = launch().prepare(&params()).await.expect("launch 1");
    assert_eq!(server.issued_for(&device).await, 1, "launch 1 issues once");
    let token_file = launch().token_cache_path();
    assert!(token_file.ends_with(TOKEN_CACHE_FILE));
    assert_eq!(mode(&token_file), 0o600, "the token store is owner-only");
    assert_eq!(mode(token_file.parent().expect("dir")), 0o700);
    assert!(token_file.with_file_name(CA_CACHE_FILE).exists());
    assert!(!first.capture_session.capture_session_id.is_empty());

    // Launches 2 and 3 reuse it.
    for round in 2..=3 {
        let prepared = launch().prepare(&params()).await.expect("reuse");
        assert_eq!(
            prepared.token, first.token,
            "launch {round} reuses the token"
        );
        assert_eq!(
            server.issued_for(&device).await,
            1,
            "launch {round} issues nothing"
        );
    }

    // Server-side revocation of the token: the next launches fail with a
    // diagnostic naming the token and `register`, and nothing is issued
    // (decision Q28).
    let token_id = server.tokens_for(&device).await[0]["token_id"]
        .as_str()
        .expect("token id")
        .to_string();
    let (status, body) = server
        .call(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "revoke: {body}");
    for round in 1..=2 {
        let error = launch().prepare(&params()).await.expect_err("a revoked token fails");
        log.line(format!("revoked token, launch {round}: {error}"));
        assert!(
            matches!(
                &error,
                RemoteProxyClientError::TokenRefused(TokenRefusal::StoredTokenRefused { token_id: id })
                    if *id == token_id
            ),
            "expected StoredTokenRefused({token_id}), got {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains(&token_id) && message.contains("ah servers proxy register"),
            "the diagnostic names the token and the remedy: {message}"
        );
        assert_eq!(
            server.issued_for(&device).await,
            1,
            "no replacement token is minted (round {round})"
        );
    }
    assert_eq!(
        launch().token_store().stored().expect("store").map(|stored| stored.token_id),
        Some(token_id.clone()),
        "the refused token stays in the store"
    );

    // Registering again (what `ah servers proxy register` does) heals it.
    let registration = token_store(&server, &device, state.path())
        .register(Some("re-registered"), None)
        .await
        .expect("register again");
    assert_eq!(
        registration.replaced,
        Some(ReplacedToken::Revoked {
            token_id: token_id.clone()
        })
    );
    let healed = launch().prepare(&params()).await.expect("launch after register");
    assert_eq!(healed.token, registration.token.token);
    assert_eq!(server.issued_for(&device).await, 2);
    assert_eq!(mode(&token_file), 0o600);

    // Negative control: a revoked device (not just a token) fails closed;
    // its launch fails on the refused stored token, and registering is
    // refused as DeviceRevoked.
    let (status, body) = server
        .call(
            reqwest::Method::POST,
            &format!("/devices/{device}/revoke"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "revoke device: {body}");
    let error = launch().prepare(&params()).await.expect_err("a revoked device fails closed");
    log.line(format!("revoked device, launch: {error}"));
    assert!(
        matches!(
            error,
            RemoteProxyClientError::TokenRefused(TokenRefusal::StoredTokenRefused { .. })
        ),
        "expected StoredTokenRefused, got {error:?}"
    );
    let error = token_store(&server, &device, state.path())
        .register(None, None)
        .await
        .expect_err("a revoked device cannot register");
    log.line(format!("revoked device, register: {error}"));
    assert!(
        matches!(
            error,
            RemoteProxyClientError::TokenRefused(TokenRefusal::DeviceRevoked)
        ),
        "expected DeviceRevoked, got {error:?}"
    );
    assert_eq!(
        server.issued_for(&device).await,
        2,
        "nothing issued to a revoked device"
    );

    // Secret hygiene: no token value in the proxy's output or the log.
    let output = proxy.output();
    for token in [&first.token, &healed.token] {
        assert!(
            !output.contains(token.expose()),
            "a token appeared in the proxy output"
        );
    }
}

/// Decision Q28: a launch after `register` presents exactly the registered
/// token to the proxy and mints none; registering again replaces the stored
/// token and revokes the old one, so the device holds one active token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_launch_uses_registered_device_token() {
    let mut log = TestLog::new("remote_proxy_launch_uses_registered_device_token");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let relay = RecordingRelay::start(&proxy).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    let launch = || client(&server, &relay.url(), None, &device, state.path());

    let registered = token_store(&server, &device, state.path())
        .register(Some("registered"), None)
        .await
        .expect("register");
    assert_eq!(registered.replaced, None, "nothing to replace yet");
    assert_eq!(
        registered.path,
        launch().token_cache_path(),
        "the store launches read"
    );
    assert_eq!(mode(&registered.path), 0o600);
    assert_eq!(server.issued_for(&device).await, 1);
    let registered_header = format!("Bearer {}", registered.token.token.expose());

    // Two launches: each presents the registered token, none issues one.
    for round in 1..=2 {
        let prepared = launch().prepare(&params()).await.expect("launch");
        assert!(
            prepared.token == registered.token.token,
            "launch {round} uses the registered token"
        );
        let presented = capture_session_credentials(&relay);
        assert_eq!(
            presented.len(),
            round,
            "one capture-session request per launch"
        );
        assert!(
            presented.iter().all(|value| *value == registered_header),
            "the proxy saw only the registered token (round {round})"
        );
        assert_eq!(
            server.issued_for(&device).await,
            1,
            "launch {round} mints no token"
        );
    }

    // Registering again replaces and revokes the stored token.
    let second = token_store(&server, &device, state.path())
        .register(None, None)
        .await
        .expect("register again");
    assert_eq!(
        second.replaced,
        Some(ReplacedToken::Revoked {
            token_id: registered.token.token_id.clone()
        })
    );
    let tokens = server.tokens_for(&device).await;
    log.line(format!(
        "tokens after re-registering: {} rows",
        tokens.len()
    ));
    let active: Vec<&str> = tokens
        .iter()
        .filter(|token| token["active"] == true)
        .filter_map(|token| token["token_id"].as_str())
        .collect();
    assert_eq!(
        active,
        vec![second.token.token_id.as_str()],
        "one active token per device"
    );
    let prepared = launch().prepare(&params()).await.expect("launch with the new token");
    assert!(
        prepared.token == second.token.token,
        "the new token is used"
    );
    assert_eq!(server.issued_for(&device).await, 2);
}

/// Decision Q29 on the device and the server, end to end: a token is never
/// requested over plain HTTP from a non-loopback server unless the device
/// allows it, and the server refuses to issue one over plain HTTP to a
/// non-loopback peer unless it allows it. Loopback HTTP works as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_token_refused_over_plain_http_to_non_loopback_server() {
    let mut log = TestLog::new("remote_proxy_token_refused_over_plain_http_to_non_loopback_server");

    // Positive control: plain HTTP to a loopback server issues the token.
    let loopback = Server::start().await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    token_store(&loopback, &device, state.path())
        .register(None, None)
        .await
        .expect("loopback http is allowed");
    assert_eq!(loopback.issued_for(&device).await, 1);

    let Some(ip) = non_loopback_local_ip() else {
        log.line("no non-loopback interface: the non-loopback phases cannot run");
        ci_skip_tracker::skip_void!("this host has no non-loopback interface address");
    };

    // A server that does not allow plain HTTP, reached at a non-loopback
    // address: the device refuses before sending anything...
    let strict = Server::start_on(std::net::SocketAddr::new(ip, 0), false).await;
    assert!(
        !strict.url().contains("127.0.0.1"),
        "a non-loopback server URL"
    );
    let store = token_store(&strict, &device, state.path());
    let error = store.register(None, None).await.expect_err("refused on the device");
    log.line(format!("device refusal: {error}"));
    assert!(
        matches!(&error, RemoteProxyClientError::PlainHttpRefused { .. }),
        "expected PlainHttpRefused, got {error:?}"
    );
    assert!(
        error.to_string().contains("llm-proxy.allow-plain-http"),
        "the diagnostic names the setting: {error}"
    );
    assert!(!store.path().exists(), "nothing is stored");

    // ...and when the device allows it, the server refuses to issue.
    let error = token_store(&strict, &device, state.path())
        .with_plain_http_allowed(true)
        .register(None, None)
        .await
        .expect_err("refused by the server");
    log.line(format!("server refusal: {error}"));
    assert!(
        matches!(
            &error,
            RemoteProxyClientError::ServerRefused { status: 403, detail, .. }
                if detail.contains("llm_proxy_plain_http_refused")
        ),
        "expected the server's llm_proxy_plain_http_refused, got {error:?}"
    );

    // A server that allows plain HTTP issues the token to a device that
    // allows it too.
    let lenient = Server::start_on(std::net::SocketAddr::new(ip, 0), true).await;
    let lenient_state = tempfile::tempdir().expect("state");
    let registration = token_store(&lenient, &device, lenient_state.path())
        .with_plain_http_allowed(true)
        .register(None, None)
        .await
        .expect("allowed on both sides");
    assert_eq!(mode(&registration.path), 0o600);
    assert_eq!(lenient.issued_for(&device).await, 1);
}

/// The device side of decision Q29 as a decision function.
#[test]
fn remote_proxy_token_channel_decision() {
    use ah_cli::llm_proxy_client::require_token_channel;
    let url = |text: &str| reqwest::Url::parse(text).expect("url");
    for allowed in [
        "https://proxy.example",
        "https://198.51.100.7:8443",
        "http://127.0.0.1:3001",
        "http://127.9.8.7",
        "http://localhost:3001",
        "http://[::1]:3001",
    ] {
        assert!(
            require_token_channel(&url(allowed), false).is_ok(),
            "{allowed} is allowed"
        );
    }
    for refused in [
        "http://proxy.example",
        "http://198.51.100.7:3001",
        "http://[2001:db8::7]:3001",
        "http://localhost.proxy.example",
        "ftp://proxy.example",
    ] {
        assert!(
            matches!(
                require_token_channel(&url(refused), false),
                Err(RemoteProxyClientError::PlainHttpRefused { .. })
            ),
            "{refused} is refused"
        );
    }
    assert!(require_token_channel(&url("http://198.51.100.7:3001"), true).is_ok());
    assert!(require_token_channel(&url("ftp://proxy.example"), true).is_err());
}

/// Decision Q30 against the real proxy: a proxy with several public names (a
/// DNS name and an address besides the one the device uses) is accepted
/// when the device's URL host is one of them, and a launch completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_with_several_public_names_is_accepted() {
    let mut log = TestLog::new("remote_proxy_ca_with_several_public_names_is_accepted");
    let server = Server::start().await;
    let proxy = Proxy::start_with_names(
        &server,
        &mut log,
        &[PUBLIC_NAME, "proxy.internal.example", "198.51.100.7"],
    )
    .await;
    let permitted = proxy.ca_json()["name_constraints"]["permitted_dns"].clone();
    assert!(
        permitted
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == "proxy.internal.example")),
        "vacuity guard: the CA permits the extra DNS name: {permitted}"
    );
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    let prepared = client(&server, &proxy.url(), None, &device, state.path())
        .prepare(&params())
        .await
        .expect("a CA with several public names is accepted");
    assert_eq!(prepared.ca.sha256, proxy.sha256());
    assert!(prepared.ca.fetched);
    // The cached certificate passes the same check on the next launch.
    let again = client(&server, &proxy.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect("from the cache");
    assert!(!again.fetched);
}

/// Decision Q30's refusals, with the hostile stand-in serving CAs whose
/// fingerprint the server reports: the URL host is not permitted; a CA
/// permits a name the report does not declare; an IP subnet; and (still) an
/// unconstrained CA.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_ca_with_several_public_names_refusals() {
    let mut log = TestLog::new("remote_proxy_ca_with_several_public_names_refusals");
    let server = Server::start().await;
    let device = device_id();
    let names = |values: &[&str]| -> Vec<PublicName> {
        values.iter().map(|value| value.parse().expect("public name")).collect()
    };
    let metadata = |constraints: &ca::NameConstraintSet| {
        json!({
            "not_after": "2036-01-01T00:00:00Z",
            "rotated_at": "2026-10-18T00:00:00Z",
            "name_constraints": serde_json::to_value(constraints).expect("constraints"),
        })
    };
    // The URL host (`localhost`) is not among the CA's public names.
    let elsewhere = ca::generate(
        "agent-harbor-test-elsewhere-ca",
        &names(&["proxy.example", "proxy.internal.example"]),
    )
    .expect("CA");
    let hostile = HostileProxy::start(&elsewhere.cert_pem).await;
    let inspected = ca::inspect(&elsewhere.cert_pem).expect("inspect");
    let constraints = inspected.name_constraints.clone().expect("constraints").constraints;
    server
        .push_registration(&hostile.url(), &metadata(&constraints), &inspected.sha256)
        .await;
    let state = tempfile::tempdir().expect("state");
    let error = client(&server, &hostile.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect_err("the URL host is not permitted");
    log.line(format!("host not permitted: {error}"));
    assert!(
        matches!(
            &error,
            RemoteProxyClientError::UnconstrainedCa(CaError::ProxyHostNotPermitted(host))
                if host == PUBLIC_NAME
        ),
        "expected ProxyHostNotPermitted, got {error:?}"
    );

    // The CA permits an extra name the server's report does not declare.
    let undeclared = ca::generate(
        "agent-harbor-test-undeclared-ca",
        &names(&[PUBLIC_NAME, "proxy.internal.example"]),
    )
    .expect("CA");
    hostile.serve(&undeclared.cert_pem);
    let inspected = ca::inspect(&undeclared.cert_pem).expect("inspect");
    let reported = ca::name_constraints_for(&names(&[PUBLIC_NAME]));
    server
        .push_registration(&hostile.url(), &metadata(&reported), &inspected.sha256)
        .await;
    let error = client(&server, &hostile.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect_err("an undeclared name is refused");
    log.line(format!("undeclared name: {error}"));
    assert!(
        matches!(
            &error,
            RemoteProxyClientError::UnconstrainedCa(CaError::DnsOutOfScope(name))
                if name == "proxy.internal.example"
        ),
        "expected DnsOutOfScope, got {error:?}"
    );
    // Negative control: the same CA with the report declaring the name is
    // accepted.
    let declared = inspected.name_constraints.clone().expect("constraints").constraints;
    server
        .push_registration(&hostile.url(), &metadata(&declared), &inspected.sha256)
        .await;
    client(&server, &hostile.url(), None, &device, state.path())
        .verified_ca()
        .await
        .expect("declared by the report: accepted");

    // An IP subnet (not a single declared address) is refused even when the
    // report lists it.
    let subnet: ca::IpSubnet = "198.51.100.0/24".parse().expect("subnet");
    let mut wide = ca::name_constraints_for(&names(&[PUBLIC_NAME]));
    wide.permitted_ip.push(subnet);
    wide.excluded_ip.retain(|excluded| !excluded.network.is_ipv4());
    let wide_ca =
        ca::generate_with_constraints("agent-harbor-test-subnet-ca", &wide, 30).expect("subnet CA");
    hostile.serve(&wide_ca.cert_pem);
    let inspected = ca::inspect(&wide_ca.cert_pem).expect("inspect");
    server
        .push_registration(&hostile.url(), &metadata(&wide), &inspected.sha256)
        .await;
    let fresh = tempfile::tempdir().expect("state");
    let error = client(&server, &hostile.url(), None, &device, fresh.path())
        .verified_ca()
        .await
        .expect_err("a subnet is refused");
    log.line(format!("subnet: {error}"));
    assert!(
        matches!(
            &error,
            RemoteProxyClientError::UnconstrainedCa(CaError::IpOutOfScope(range))
                if range == "198.51.100.0/24"
        ),
        "expected IpOutOfScope, got {error:?}"
    );

    // An unconstrained CA is still refused, whatever the report declares.
    let unconstrained = generate_ca("agent-harbor-test-unconstrained-multi").expect("CA");
    hostile.serve(&unconstrained.cert_pem);
    let sha = ca::fingerprint(&unconstrained.cert_der);
    server.push_registration(&hostile.url(), &metadata(&declared), &sha).await;
    let error = client(&server, &hostile.url(), None, &device, fresh.path())
        .verified_ca()
        .await
        .expect_err("unconstrained is refused");
    assert!(
        matches!(
            error,
            RemoteProxyClientError::UnconstrainedCa(CaError::Unconstrained)
        ),
        "expected Unconstrained, got {error:?}"
    );
}

/// Decision Q28's other two store rules: launches that start together on a
/// device with an empty store register it once between them (the store is
/// re-read under its lock), and a token the store records as expired is
/// renewed by the next launch, which revokes it, so the device still holds
/// one active token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_token_store_registers_once_and_renews_expired() {
    let mut log = TestLog::new("remote_proxy_token_store_registers_once_and_renews_expired");
    let server = Server::start().await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");

    // Concurrent first launches.
    let stores: Vec<DeviceTokenStore> =
        (0..6).map(|_| token_store(&server, &device, state.path())).collect();
    let results =
        futures::future::join_all(stores.iter().map(DeviceTokenStore::usable_or_register)).await;
    let mut ids = Vec::new();
    let mut fresh = 0;
    for result in results {
        let (stored, issued) = result.expect("a concurrent first launch");
        ids.push(stored.token_id);
        fresh += usize::from(issued);
    }
    log.line(format!("concurrent launches: {fresh} issued, ids {ids:?}"));
    assert_eq!(
        fresh, 1,
        "exactly one of the concurrent launches registered"
    );
    assert!(ids.iter().all(|id| *id == ids[0]), "all use the same token");
    assert_eq!(server.issued_for(&device).await, 1, "one token per device");

    // An expired token in the store is renewed, and the old one revoked.
    let store = token_store(&server, &device, state.path());
    let path = store.path();
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read store"))
            .expect("store JSON");
    record["expires_at"] = json!("2020-01-01T00:00:00Z");
    std::fs::write(&path, serde_json::to_string(&record).expect("JSON")).expect("rewrite store");
    assert_eq!(mode(&path), 0o600, "still owner-only");
    let (renewed, issued) = store.usable_or_register().await.expect("renewal");
    assert!(issued, "the expired token is renewed");
    assert_ne!(renewed.token_id, ids[0], "a new token");
    assert_eq!(server.issued_for(&device).await, 2);
    let active: Vec<String> = server
        .tokens_for(&device)
        .await
        .iter()
        .filter(|token| token["active"] == true)
        .filter_map(|token| token["token_id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        active,
        vec![renewed.token_id.clone()],
        "the expired token is revoked"
    );
    assert_eq!(mode(&path), 0o600);
    let (again, issued) = store.usable_or_register().await.expect("reuse");
    assert!(!issued);
    assert_eq!(again.token_id, renewed.token_id);
}

// ---------------------------------------------------------------------------
// Transient connection failures (decision Q103)
// ---------------------------------------------------------------------------

/// Every `tracing` event of this test binary, formatted, so a test can see
/// the client's retry log. Installed once; tests tell their own events apart
/// by the loopback ports they use.
fn captured_log() -> String {
    static BUFFER: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    let buffer = BUFFER.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || CapturedWriter(sink.clone()))
            .finish();
        // Another test installing a subscriber first only loses the log.
        let _ = tracing::subscriber::set_global_default(subscriber);
        buffer
    });
    String::from_utf8_lossy(&buffer.lock().expect("log buffer")).into_owned()
}

struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A loopback port nothing listens on (bound once and released, so the
/// kernel refuses connections to it).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port()
}

/// A transparent TCP forwarder to `upstream` that starts listening on `port`
/// only after `delay`: until then a connection to it is refused, as one to a
/// server or proxy that is being restarted is. It counts the connections it
/// accepts and forwards their bytes unchanged both ways (TLS passes through
/// it end to end); it never answers on its own.
struct LateForwarder {
    port: u16,
    accepted: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LateForwarder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LateForwarder {
    fn start(upstream: std::net::SocketAddr, delay: Duration) -> Self {
        let port = free_port();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        let task = tokio::spawn(async move {
            sleep(delay).await;
            let listener =
                TcpListener::bind(("127.0.0.1", port)).await.expect("bind the late forwarder");
            while let Ok((mut client, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        Self {
            port,
            accepted,
            task,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A `[servers.home]` catalog naming the server at `url`, with `server`'s
/// owner key (or `api_key`), in `dir`.
fn catalog_for(dir: &Path, url: &str, api_key: &str) -> ServerAccessContext {
    let key_file = dir.join("server.apikey");
    std::fs::write(&key_file, api_key).expect("key file");
    let catalog = dir.join("config.toml");
    std::fs::write(
        &catalog,
        format!(
            "[servers.home]\nurl = \"{url}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\nenabled = true\n",
            key_file.display()
        ),
    )
    .expect("catalog");
    ServerAccessContext {
        user_config_path: catalog,
        credentials_dir: None,
        catalog_read: ah_cli::server_catalog::CatalogRead::MigrateInlineKeys,
    }
}

/// A client reaching the server at `server_url` through `access`, for the
/// proxy at `proxy_url`, drawing retries from `retry`.
fn client_via(
    access: &ServerAccessContext,
    server_url: &str,
    proxy_url: &str,
    device: &str,
    state_dir: &Path,
    retry: &ConnectRetry,
) -> RemoteProxyClient {
    let target = RestTargetArgs::default()
        .client_for_server_in("home", access)
        .expect("resolve the server through the catalog");
    RemoteProxyClient::new(
        RemoteLlmProxy {
            url: LlmProxyUrl::parse(proxy_url).expect("proxy url"),
            server: Some("home".to_string()),
            ca_sha256: None,
        },
        server_url.to_string(),
        target,
        device.to_string(),
        state_dir,
    )
    .with_connect_retry(retry.clone())
}

/// Decision Q103: a server and a proxy that refuse connections for a moment
/// (each comes up while the launch's budget lasts) do not fail the launch;
/// each retry is logged with the endpoint it was for, and the budget the
/// launch's calls share is drawn down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_launch_rides_out_a_briefly_unreachable_server_and_proxy() {
    let mut log =
        TestLog::new("remote_proxy_launch_rides_out_a_briefly_unreachable_server_and_proxy");
    let _ = captured_log();
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let server_addr: std::net::SocketAddr = server
        .url()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .expect("server addr");
    // The server comes up 600 ms after the first attempt (two retries:
    // 250 ms, 500 ms); the proxy 1.5 s after it, so the CA fetch, made at
    // about 0.75 s, is refused once and served after the 1 s delay.
    let server_late = LateForwarder::start(server_addr, Duration::from_millis(600));
    let proxy_late = LateForwarder::start(proxy.addr, Duration::from_millis(1500));
    let server_url = format!("http://127.0.0.1:{}", server_late.port);
    let proxy_url = format!("https://{PUBLIC_NAME}:{}", proxy_late.port);
    let dir = tempfile::tempdir().expect("catalog dir");
    let access = catalog_for(dir.path(), &server_url, &server.owner_key);
    let state = tempfile::tempdir().expect("state");
    let retry = ConnectRetry::new();
    let started = std::time::Instant::now();

    let prepared = client_via(
        &access,
        &server_url,
        &proxy_url,
        &device_id(),
        state.path(),
        &retry,
    )
    .prepare(&params())
    .await
    .expect("the launch is prepared once the server and the proxy are up");
    let elapsed = started.elapsed();
    log.line(format!(
        "prepared in {elapsed:?}: {}",
        prepared.capture_session.capture_session_id
    ));
    assert!(server_late.accepted() >= 1 && proxy_late.accepted() >= 1);
    let spent = connect_retry::DEFAULT_SCHEDULE.len() - retry.remaining().len();
    assert!(
        spent >= 3,
        "the server's and the proxy's retries share the budget ({spent} spent)"
    );
    assert!(elapsed < Duration::from_secs(10), "bounded: {elapsed:?}");

    let captured = captured_log();
    let retries_of = |port: u16| {
        captured
            .lines()
            .filter(|line| line.contains("transient connection failure; retrying"))
            .filter(|line| line.contains(&format!(":{port}/")))
            .count()
    };
    assert!(
        retries_of(server_late.port) >= 1,
        "the server's retries are logged:\n{captured}"
    );
    assert!(
        retries_of(proxy_late.port) >= 1,
        "the proxy's retries are logged:\n{captured}"
    );
}

/// Decision Q103: a server that stays down fails the launch with the clear
/// "unreachable" diagnostic, saying it retried, once the budget is spent —
/// within a bounded time — and a proxy that stays down (refused, or a name
/// that does not resolve) does the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_launch_refuses_a_server_or_proxy_that_stays_down() {
    let mut log = TestLog::new("remote_proxy_launch_refuses_a_server_or_proxy_that_stays_down");
    let budget: Duration = connect_retry::DEFAULT_SCHEDULE.iter().sum();

    // The server is down.
    let dir = tempfile::tempdir().expect("catalog dir");
    let down = format!("http://127.0.0.1:{}", free_port());
    let access = catalog_for(dir.path(), &down, "owner-key-unused");
    let state = tempfile::tempdir().expect("state");
    let started = std::time::Instant::now();
    let error = client_via(
        &access,
        &down,
        "https://localhost:9",
        &device_id(),
        state.path(),
        &ConnectRetry::new(),
    )
    .prepare(&params())
    .await
    .expect_err("the server is down");
    let elapsed = started.elapsed();
    log.line(format!("server down after {elapsed:?}: {error}"));
    assert!(
        matches!(error, RemoteProxyClientError::ServerUnreachable { .. }),
        "{error}"
    );
    let message = error.to_string();
    assert!(message.contains("is unreachable"), "{message}");
    assert!(message.contains("retried 4 times over 3.75 s"), "{message}");
    assert!(elapsed >= budget, "the whole budget is used: {elapsed:?}");
    assert!(
        elapsed < budget + Duration::from_secs(3),
        "bounded: {elapsed:?}"
    );

    // The server is up and vouches for a proxy, which is down or whose
    // name does not resolve.
    let server = Server::start().await;
    let _proxy = Proxy::start(&server, &mut log).await;
    for proxy_url in [
        format!("https://{PUBLIC_NAME}:{}", free_port()),
        // RFC 6761 § 6.4: `.invalid` never resolves.
        "https://agent-harbor-retry-test.invalid:443".to_string(),
    ] {
        let state = tempfile::tempdir().expect("state");
        let started = std::time::Instant::now();
        let error = client(&server, &proxy_url, None, &device_id(), state.path())
            .with_connect_retry(ConnectRetry::new())
            .prepare(&params())
            .await
            .expect_err("the proxy is down");
        let elapsed = started.elapsed();
        log.line(format!("proxy {proxy_url} down after {elapsed:?}: {error}"));
        assert!(
            matches!(error, RemoteProxyClientError::ProxyUnreachable { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("retried 4 times"), "{error}");
        assert!(elapsed >= budget, "{proxy_url}: {elapsed:?}");
        assert!(
            elapsed < budget + Duration::from_secs(5),
            "{proxy_url}: {elapsed:?}"
        );
    }
}

/// Decision Q103: failures a retry cannot fix are not retried. A proxy
/// listener whose certificate does not chain to the verified CA (a TLS
/// failure at connect) is refused after one connection, and a server that
/// answers `401` (a wrong key) is refused at once; neither draws on the
/// budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_proxy_launch_does_not_retry_tls_failures_or_answers() {
    let mut log = TestLog::new("remote_proxy_launch_does_not_retry_tls_failures_or_answers");
    let server = Server::start().await;
    let proxy = Proxy::start(&server, &mut log).await;
    let device = device_id();
    let state = tempfile::tempdir().expect("state");
    // A first launch caches the verified CA, so the next one goes straight
    // to the capture session over TLS that trusts only that CA.
    client(&server, &proxy.url(), None, &device, state.path())
        .prepare(&params())
        .await
        .expect("first launch");

    // A TLS listener on `localhost` presenting a leaf of another CA: the
    // stand-in for a listener the device must not trust (module header).
    let other = generate_ca("agent-harbor-test-retry-mismatch").expect("CA");
    let acceptor = acceptor(&other.cert_pem, &other.key_pem, &other.cert_der);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = accepted.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(stream).await;
            });
        }
    });
    let retry = ConnectRetry::new();
    let started = std::time::Instant::now();
    let error = client(
        &server,
        &format!("https://{PUBLIC_NAME}:{port}"),
        None,
        &device,
        state.path(),
    )
    .with_connect_retry(retry.clone())
    .prepare(&params())
    .await
    .expect_err("the certificate is not trusted");
    let elapsed = started.elapsed();
    task.abort();
    log.line(format!("TLS mismatch after {elapsed:?}: {error}"));
    assert!(
        matches!(error, RemoteProxyClientError::ProxyUnreachable { .. }),
        "{error}"
    );
    assert!(!error.to_string().contains("retried"), "{error}");
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one connection"
    );
    assert_eq!(
        retry.remaining().len(),
        connect_retry::DEFAULT_SCHEDULE.len()
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "refused at once: {elapsed:?}"
    );

    // The server answers 401 to a wrong key.
    let dir = tempfile::tempdir().expect("catalog dir");
    let access = catalog_for(dir.path(), &server.url(), "not-the-owner-key");
    let retry = ConnectRetry::new();
    let error = client_via(
        &access,
        &server.url(),
        &proxy.url(),
        &device,
        state.path(),
        &retry,
    )
    .prepare(&params())
    .await
    .expect_err("the key is wrong");
    log.line(format!("wrong key: {error}"));
    assert!(
        matches!(error, RemoteProxyClientError::ServerRefused { .. }),
        "{error}"
    );
    assert_eq!(
        retry.remaining().len(),
        connect_retry::DEFAULT_SCHEDULE.len()
    );
}
