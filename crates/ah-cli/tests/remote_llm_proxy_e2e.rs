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
//! - **Sandboxed device** (`e2e_remote_proxy_works_under_default_linux_sandbox`):
//!   the real `ah claude` with its default Linux namespace sandbox. The relay
//!   runs inside the sandbox's network namespace, whose `127.0.0.1` is its
//!   own, so it reaches the proxy on the host's loopback the way the sandbox
//!   reaches any host-loopback LLM endpoint (and the repository's local
//!   capture tests reach their mock upstream): through slirp4netns at the
//!   gateway `10.0.2.2`, for that one port only
//!   (`sandbox_core::SLIRP_HOST_ADDR`, `with_host_loopback_ports`). A proxy on
//!   another host would be reached through the sandbox's egress allowlist
//!   instead; this topology exercises the same allowlist with the gateway's
//!   address. Gated like the repository's other sandboxed-launch tests
//!   (`ah sandbox -- true` probe, `ci_skip_tracker::skip!`).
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
//! - **Replayed provider streams** (the usage-feed tests, LRC-AREQ1): the
//!   simulated provider answers each scripted turn with the repository's
//!   Anthropic Messages stream fixture, given the turn's ids and usage
//!   (`Provider::start_with`); the probe agent plays the session's requests
//!   and writes Claude Code's transcript entries for them (`--script`).
//!   Justification: the usage counts asserted must be known in advance and
//!   no metered provider call is made; the proxy, the recorder and the hub
//!   that carry the records run for real. The live view is the real
//!   recorder's live viewer in a pseudo-terminal; what its usage ledger
//!   counted is read from the recorder's log line at the ledger (the status
//!   row that will render the ledger's figures is a later milestone's).
//! - **TTL 0** on the proxy's introspection cache: duration reduction, so a
//!   revocation is seen on the next request.
//!
//! Every key and token is a fake test value; the device token is read back
//! from `ah`'s own owner-only token cache only to prove it is absent
//! elsewhere.

use ah_process_output::ReliableOutput;
#[path = "common/host_names.rs"]
mod host_names;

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
use host_names::{HostNames, sandbox_available_under};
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
/// The hub's context poller-freshness window in the context breakdown test:
/// short, so a stopped proxy is refused within seconds.
const CONTEXT_POLLER_FRESH: Duration = Duration::from_secs(2);
const LAUNCH_DEADLINE: Duration = Duration::from_secs(240);
const PLACEHOLDER: &str = "ah-proxy-managed";
/// The fake key of the proxy host's default Claude account: the "real"
/// credential, which exists only on the proxy host.
const HOST_CLAUDE_KEY: &str = "sk-ant-api03-fake-remote-e2e-proxy-host-key";
const HOST_CLAUDE_ACCOUNT: &str = "host-claude";
/// A second Claude account that exists only in the proxy host's registry,
/// selected with `--account` (decision Q2); the device has no such account.
const HOST_TEAM_ACCOUNT: &str = "host-claude-team";
const HOST_TEAM_KEY: &str = "sk-ant-api03-fake-remote-e2e-proxy-host-team-key";
/// A key the device's own registry holds under the same account name as
/// [`HOST_TEAM_ACCOUNT`]; remote mode never resolves or projects it.
const DEVICE_TEAM_KEY: &str = "sk-ant-api03-fake-remote-e2e-device-registry-key";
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
    /// The request body, when its head gave a `content-length`.
    body: String,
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

/// The answers a replaying provider gives, by the `x-e2e-turn` header of the
/// request: its extra response headers and its SSE body.
type ReplayAnswers = Arc<HashMap<String, (Vec<(String, String)>, String)>>;

impl Provider {
    async fn start(dir: &Path) -> Self {
        Self::start_with(dir, None).await
    }

    /// A provider that answers a request naming one of `replay`'s turns in its
    /// `x-e2e-turn` header with that turn's recorded stream, and every other
    /// request as [`Provider::start`]'s does.
    async fn start_with(dir: &Path, replay: Option<ReplayAnswers>) -> Self {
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
                let replay = replay.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some((head, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let seen = Seen { head, body };
                    let turn = seen.header_values("x-e2e-turn").pop();
                    let _ = tx.send(seen);
                    let replayed = turn.and_then(|turn| replay.as_ref()?.get(&turn).cloned());
                    if let Some((headers, body)) = replayed {
                        let extra: String = headers
                            .iter()
                            .map(|(name, value)| format!("{name}: {value}\r\n"))
                            .collect();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{extra}\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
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

/// Read one request: its head, and its body when the head gives a
/// `content-length` (empty otherwise).
async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> Option<(String, String)> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        let read = timeout(STEP_TIMEOUT, stream.read(&mut chunk)).await.ok()?.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let length = Seen {
        head: head.clone(),
        body: String::new(),
    }
    .header_values("content-length")
    .pop()
    .and_then(|value| value.parse::<usize>().ok())
    .unwrap_or(0);
    let mut body = buffer[end + 4..].to_vec();
    while body.len() < length {
        let read = timeout(STEP_TIMEOUT, stream.read(&mut chunk)).await.ok()?.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some((head, String::from_utf8_lossy(&body).into_owned()))
}

// ---------------------------------------------------------------------------
// The real server
// ---------------------------------------------------------------------------

struct Server {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
    /// Another member's API key (attributed to the user `bob`): the context
    /// breakdown's negative control (LRC-AREQ4), whose records are the owner's.
    bob_key: String,
    service_token: String,
}

impl Server {
    async fn start() -> Self {
        Self::start_with_scopes(&[]).await
    }

    /// [`Server::start`], with the proxy's service token minted with `scopes`.
    async fn start_with_scopes(scopes: &[&str]) -> Self {
        Self::start_with_poller_fresh(scopes, ah_rest_server::context_asks::POLLER_FRESH).await
    }

    /// [`Server::start_with_scopes`], with the hub counting a proxy as
    /// polling for `context_poller_fresh` after its last context poll ended
    /// (`ServerConfig::context_poller_fresh`).
    async fn start_with_poller_fresh(scopes: &[&str], context_poller_fresh: Duration) -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let bob_key = format!("bob-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::from([(bob_key.clone(), "bob".to_string())])),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            context_poller_fresh,
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let mut server = Self {
            harness,
            http: reqwest::Client::builder().no_proxy().build().expect("http"),
            owner_key,
            bob_key,
            service_token: String::new(),
        };
        let (status, body) = server
            .call(
                reqwest::Method::POST,
                "/service-tokens",
                Some(json!({"name": "e2e-proxy", "scopes": scopes})),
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
    /// The name the proxy's certificate carries and the device's URL names
    /// (`--public-name`).
    public_name: &'static str,
    /// The address it listens on: this host's loopback, or a non-loopback
    /// address of this host the sandbox reaches through its uplink.
    listen_ip: std::net::IpAddr,
    work: PathBuf,
    state_dir: PathBuf,
    runs: usize,
    output_paths: Vec<PathBuf>,
    /// Further `serve-remote` arguments (`Proxy::start_with_args`).
    extra_args: Vec<String>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Proxy {
    async fn start(server: &Server, provider: &Provider, work: &Path, log: &mut TestLog) -> Self {
        Self::start_named(server, provider, work, PUBLIC_NAME, log).await
    }

    /// [`Proxy::start`] with further `serve-remote` arguments.
    async fn start_with_args(
        server: &Server,
        provider: &Provider,
        work: &Path,
        extra_args: &[&str],
        log: &mut TestLog,
    ) -> Self {
        let loopback = std::net::Ipv4Addr::LOCALHOST.into();
        Self::start_at_with(
            server,
            provider,
            work,
            PUBLIC_NAME,
            loopback,
            extra_args.iter().map(|arg| arg.to_string()).collect(),
            log,
        )
        .await
    }

    /// [`Proxy::start`] with the proxy known to the device as `public_name`.
    async fn start_named(
        server: &Server,
        provider: &Provider,
        work: &Path,
        public_name: &'static str,
        log: &mut TestLog,
    ) -> Self {
        let loopback = std::net::Ipv4Addr::LOCALHOST.into();
        Self::start_at(server, provider, work, public_name, loopback, log).await
    }

    /// [`Proxy::start_named`], listening on `listen_ip`.
    async fn start_at(
        server: &Server,
        provider: &Provider,
        work: &Path,
        public_name: &'static str,
        listen_ip: std::net::IpAddr,
        log: &mut TestLog,
    ) -> Self {
        Self::start_at_with(
            server,
            provider,
            work,
            public_name,
            listen_ip,
            Vec::new(),
            log,
        )
        .await
    }

    /// [`Proxy::start_at`] with further `serve-remote` arguments.
    async fn start_at_with(
        server: &Server,
        provider: &Provider,
        work: &Path,
        public_name: &'static str,
        listen_ip: std::net::IpAddr,
        extra_args: Vec<String>,
        log: &mut TestLog,
    ) -> Self {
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
        for (name, key) in [
            (HOST_CLAUDE_ACCOUNT, HOST_CLAUDE_KEY),
            (HOST_TEAM_ACCOUNT, HOST_TEAM_KEY),
        ] {
            let account = ah_credentials::Account::new(
                name.to_string(),
                ah_credentials::AgentSoftware::Claude,
            );
            registry.add_account(account.clone()).await.expect("add account");
            registry.save().await.expect("save registry");
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                &json!({ "ANTHROPIC_API_KEY": key }),
                None,
                None,
            )
            .await
            .expect("write account credentials");
        }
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
            public_name,
            listen_ip,
            work: work.to_path_buf(),
            state_dir: work.join("proxy-state"),
            runs: 0,
            output_paths: Vec::new(),
            extra_args,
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
            // The key stays in ca-key.pem (debug builds only): a test never
            // touches the login Keychain or the Secret Service (RLP-AREQ3).
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .arg("--listen")
            .arg(std::net::SocketAddr::new(self.listen_ip, self.port).to_string())
            .args(["--public-name", self.public_name])
            .arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--token-verifier")
            .arg(format!("server:{}", server.url()))
            .arg("--server-service-token-file")
            .arg(self.work.join("service-token"))
            .args(["--token-cache-ttl", "0", "--ca-watch-interval", "1"])
            .args(&self.extra_args)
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
        format!("https://{}:{}", self.public_name, self.port)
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
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["serve-remote", "rotate-ca", "--state-dir"])
            .arg(&self.state_dir)
            .args(["--public-name", self.public_name])
            .reliable_output()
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

    /// Name the status row's widgets in the user file
    /// (`[tui.status-bar] template`, read from `AH_HOME/config.toml` alone):
    /// written ahead of what [`Device::write_config`] wrote, so `[llm-proxy]`
    /// still ends the file for [`Device::append_llm_proxy`].
    fn write_status_template(&self, template: &str) {
        let path = self.ah_home.join("config.toml");
        let rest = std::fs::read_to_string(&path).expect("config");
        std::fs::write(
            &path,
            format!("[tui.status-bar]\ntemplate = \"{template}\"\n\n{rest}"),
        )
        .expect("status-row template");
    }

    /// Append `lines` to the `[llm-proxy]` section [`Device::write_config`]
    /// wrote last (the section ends the file).
    fn append_llm_proxy(&self, lines: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.ah_home.join("config.toml"))
            .expect("config");
        file.write_all(lines.as_bytes()).expect("append config");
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
struct LaunchOptions<'a> {
    /// Hold the agent's request until this file exists (and announce the
    /// agent is running in `ready`).
    hold: Option<(PathBuf, PathBuf)>,
    /// Launch through the recorded direct launcher (`ah claude`, with
    /// `--no-monitoring`) writing the AHR recording here, instead of
    /// `ah agent start --no-record`.
    recording: Option<PathBuf>,
    /// Launch through the default sandboxed direct launcher (`ah claude`
    /// without `--no-sandbox`: the Linux namespace sandbox), instead of
    /// `ah agent start --no-record`. The stand-in agent and its report live
    /// in the working copy, which the sandbox mounts writable.
    sandboxed: bool,
    /// Run `ah` with this host's name service replaced by these names
    /// ([`HostNames`]): a proxy name this host resolves and the sandbox's
    /// own resolver does not.
    host_names: Option<&'a HostNames>,
    /// Addresses the stand-in agent tries to connect to directly
    /// (`--connect-probe`), bypassing the relay.
    connect_probes: Vec<std::net::SocketAddr>,
    /// `--account`: in remote mode, an account of the proxy host's registry.
    account: Option<&'static str>,
    /// Further `ah agent start` options (the plain launch only).
    extra_args: Vec<&'static str>,
    /// The launcher flags a launch's `agents[]` entry carries for its account
    /// choice (`AccountChoice::cli_args`, M13), put after `--account` (the
    /// plain launch only).
    launch_account_args: Vec<String>,
    /// The recorded launch keeps monitoring on (no `--no-monitoring`), so its
    /// recorder watches the agent's transcript (LRC-AREQ1's fallback).
    monitoring: bool,
    /// The stand-in agent plays this session script (`--script`) instead of
    /// its one request.
    probe_script: Option<PathBuf>,
    /// Record the launch with the headless passthrough recorder the REST
    /// executor runs (`ah agent record --passthrough --headless -- ah agent
    /// start ...`), writing the AHR recording here, instead of a direct
    /// launcher.
    passthrough_recording: Option<PathBuf>,
    /// Run the recorded launch interactively, with its live viewer, in a
    /// pseudo-terminal this test owns ([`LiveView`]), instead of
    /// `--non-interactive --no-viewer`.
    live_view: Option<LiveView>,
    /// Arguments passed to the agent after `--` (the recorded launch only),
    /// such as Claude Code's `--resume <id>`.
    passthrough: Vec<String>,
}

/// A recorded launch run with its live viewer (`specs/LLM-Request-Capture.md`
/// LRC-AREQ1: the records reach "the live viewer"). The live view counts each
/// usage record in its usage ledger, the input of the status row's cost and
/// context figures, and logs what it counted ("live view counted a usage
/// record", `ah_tui::record::LIVE_USAGE_LOG_TARGET`) at the one place the
/// ledger changes; the test reads those lines from the recorder's log. The
/// stand-in agent stays running after its requests (`--wait-after`), as an
/// interactive agent does between turns, until the live view counted
/// `expect_counted` requests (or [`LIVE_VIEW_PATIENCE`] passed): the live
/// viewer ends with its agent, so a record that arrives after the agent
/// exited reaches the recording but no live view.
struct LiveView {
    /// The recorder's log (`AH_LOG_FILE`).
    log_file: PathBuf,
    /// The stand-in agent exits once this file exists.
    release: PathBuf,
    /// How many requests the live view must count before the agent is let go.
    expect_counted: usize,
    /// What the test types into the live view once it counted them, step by
    /// step, while the agent still runs (empty: nothing).
    script: Vec<LiveStep>,
    /// The screen after each step of [`Self::script`]: its label and the
    /// text of the screen as a terminal shows it.
    screens: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

/// One step of a [`LiveView`] script: the bytes a terminal sends the live
/// viewer, and the text its screen must then show (the step waits for it, up
/// to [`LIVE_VIEW_PATIENCE`], and records the screen either way).
struct LiveStep {
    label: &'static str,
    send: Vec<u8>,
    wait_for: String,
}

/// How long the live view may take to count every record of the session.
/// The transcript fallback waits [`ah_tui::live_usage_feed::TRANSCRIPT_GRACE`]
/// for a proxy's record first.
const LIVE_VIEW_PATIENCE: Duration = Duration::from_secs(90);
/// The live view's terminal size.
const LIVE_VIEW_SIZE: (u16, u16) = (140, 40);

/// One "live view counted a usage record" line of the recorder's log.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveCounted {
    request_id: String,
    role: String,
    source: String,
    /// How many requests the live view's ledger counted after this record.
    counted: usize,
    /// Whether the ledger's figures were then partial.
    partial: bool,
}

/// `text` without its ANSI escape sequences (a plaintext log may carry
/// them; `ah`'s log file is coloured).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// What the live view counted, by the recorder's log lines (plaintext or
/// JSON).
fn live_counted(log_file: &Path) -> Vec<LiveCounted> {
    const MESSAGE: &str = "live view counted a usage record";
    let text = std::fs::read_to_string(log_file).unwrap_or_default();
    text.lines()
        .filter(|line| line.contains(MESSAGE))
        .filter_map(|line| {
            let line = strip_ansi(line);
            let field = |name: &str| -> Option<String> {
                if let Ok(json) = serde_json::from_str::<Value>(&line) {
                    let value = &json["fields"][name];
                    return value
                        .as_str()
                        .map(str::to_string)
                        .or_else(|| (!value.is_null()).then(|| value.to_string()));
                }
                line.split_whitespace()
                    .find_map(|token| token.strip_prefix(&format!("{name}=")))
                    .map(|value| value.trim_matches('"').to_string())
            };
            Some(LiveCounted {
                request_id: field("request_id")?,
                role: field("role")?,
                source: field("source")?,
                counted: field("counted")?.parse().ok()?,
                partial: field("partial")? == "true",
            })
        })
        .collect()
}

/// Run `command` (the recorded launch) in a pseudo-terminal this test owns,
/// answering the terminal queries the live viewer makes, until it exits;
/// the stand-in agent is let go once the live view counted what `live`
/// expects. Returns the exit status and what the terminal received.
async fn run_with_live_view(
    command: tokio::process::Command,
    live: &LiveView,
    log: &mut TestLog,
) -> (std::process::ExitStatus, String) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};
    let std_command = command.as_std();
    let mut builder = CommandBuilder::new(std_command.get_program());
    builder.args(std_command.get_args());
    for (name, value) in std_command.get_envs() {
        match value {
            Some(value) => builder.env(name, value),
            None => builder.env_remove(name),
        }
    }
    if let Some(dir) = std_command.get_current_dir() {
        builder.cwd(dir);
    }
    builder.env("TERM", "xterm-256color");
    let (cols, rows) = LIVE_VIEW_SIZE;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open the live view's terminal");
    let mut child = pair.slave.spawn_command(builder).expect("spawn the recorded launch");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("terminal reader");
    // What the terminal types: its answers to the viewer's queries and the
    // keys a [`LiveStep`] sends, through the one writer.
    let replies = Arc::new(std::sync::Mutex::new(
        pair.master.take_writer().expect("terminal writer"),
    ));
    let reader_replies = Arc::clone(&replies);
    // The screen the viewer draws: the bytes it writes, read as a terminal
    // reads them (the steps of a [`LiveView`] script read it).
    let screen = Arc::new(std::sync::Mutex::new(vt100::Parser::new(rows, cols, 0)));
    let reader_screen = Arc::clone(&screen);
    let received = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let reader_received = Arc::clone(&received);
    // The terminal: drain what the viewer draws, and answer its cursor
    // position (`CSI 6 n`) and device attribute (`CSI c`) queries.
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            let data = &buf[..n];
            let text = String::from_utf8_lossy(data);
            if let Ok(mut replies) = reader_replies.lock() {
                for _ in 0..text.matches("\x1b[6n").count() {
                    let _ = replies.write_all(b"\x1b[1;1R");
                }
                for _ in 0..(text.matches("\x1b[c").count() + text.matches("\x1b[0c").count()) {
                    let _ = replies.write_all(b"\x1b[?62;22c");
                }
                let _ = replies.flush();
            }
            if let Ok(mut screen) = reader_screen.lock() {
                screen.process(data);
            }
            if let Ok(mut received) = reader_received.lock() {
                received.extend_from_slice(data);
            }
        }
    });
    let started = std::time::Instant::now();
    let mut released = false;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if !released {
            let counted = live_counted(&live.log_file);
            if counted.iter().map(|line| line.counted).max().unwrap_or(0) >= live.expect_counted
                || started.elapsed() > LIVE_VIEW_PATIENCE
            {
                // The script types into the live view while the agent is
                // still running, and reads the screen after each step.
                for step in &live.script {
                    if !step.send.is_empty() {
                        let mut typed = replies.lock().expect("terminal writer");
                        typed.write_all(&step.send).expect("type into the live view");
                        typed.flush().expect("flush");
                    }
                    let step_started = std::time::Instant::now();
                    let text = loop {
                        let text = screen.lock().expect("screen").screen().contents();
                        if text.contains(&step.wait_for)
                            || step_started.elapsed() > LIVE_VIEW_PATIENCE
                        {
                            break text;
                        }
                        sleep(Duration::from_millis(100)).await;
                    };
                    live.screens.lock().expect("screens").push((step.label.to_string(), text));
                }
                log.line(format!(
                    "letting the agent go after {:?}: the live view counted {counted:?}",
                    started.elapsed()
                ));
                std::fs::write(&live.release, b"go").expect("release the stand-in");
                released = true;
            }
        }
        if started.elapsed() > LAUNCH_DEADLINE {
            let _ = child.kill();
            panic!(
                "the live launch did not finish (log {})",
                log.path.display()
            );
        }
        sleep(Duration::from_millis(200)).await;
    };
    drop(pair.master);
    let output = String::from_utf8_lossy(&received.lock().expect("received")).into_owned();
    let raw = if status.success() {
        0
    } else {
        i32::try_from(status.exit_code()).unwrap_or(255).clamp(1, 255) << 8
    };
    (std::os::unix::process::ExitStatusExt::from_raw(raw), output)
}

/// `ah` as the device runs it: free of the test runner's own session,
/// credentials and proxy variables, with the device's homes, configuration
/// and proxy state (token store, verified CA) and its working copy as the
/// current directory.
fn device_ah(device: &Device) -> tokio::process::Command {
    device_ah_with(device, None)
}

/// [`device_ah`], under `host_names` when given.
fn device_ah_with(device: &Device, host_names: Option<&HostNames>) -> tokio::process::Command {
    let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
    let mut command = match host_names {
        Some(names) => names.command(ah),
        None => tokio::process::Command::new(ah),
    };
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_", "OPENAI_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY"
            // Claude Code's auto-updater switch: a remote-mode launch sets
            // it itself (decision Q104), which a test must see.
            || name == "DISABLE_AUTOUPDATER";
        // The test run's own isolation stays: the suite identity binds the
        // daemon this launch starts to the run (it ends with the run, and the
        // suite guard sees it), and `AH_MANAGED_CONFIG` keeps the host's
        // managed configuration, which declares the production server, out
        // of it. Without them, test daemons of this file signed in to the
        // production hub and outlived their run (issues/2026-12-03-test-
        // daemons-signed-in-to-the-production-hub-through-the-hosts-managed-
        // config-security.org).
        let test_run_isolation = name.starts_with("AH_TEST_SUITE_")
            || ["AH_TEST_HARNESS", "AH_MANAGED_CONFIG"].contains(&name);
        if ambient
            && !test_run_isolation
            && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name)
        {
            command.env_remove(name);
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
        .env("AH_HOME", &device.ah_home);
    command
}

/// Run `ah agent start --agent claude` on `device` with the probe agent.
async fn launch(
    device: &mut Device,
    provider: &Provider,
    options: LaunchOptions<'_>,
    log: &mut TestLog,
) -> Launch {
    device.launches += 1;
    let run = device.launches;
    // A sandboxed agent sees a private /tmp and writes only to its working
    // copy, so there the stand-in and its report live in the working copy.
    let probe_dir = if options.sandboxed {
        device.work.join(".probe")
    } else {
        device.dir.path().to_path_buf()
    };
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let report_path = probe_dir.join(format!("probe-report-{run}.json"));
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let mut hold_args = String::new();
    if let Some((ready, release)) = &options.hold {
        hold_args = format!(
            " --ready-file {} --wait-for {}",
            shell_words::quote(&ready.to_string_lossy()),
            shell_words::quote(&release.to_string_lossy())
        );
    }
    for addr in &options.connect_probes {
        hold_args.push_str(&format!(" --connect-probe {addr}"));
    }
    if let Some(script) = &options.probe_script {
        hold_args.push_str(&format!(
            " --script {}",
            shell_words::quote(&script.to_string_lossy())
        ));
    }
    if let Some(live) = &options.live_view {
        hold_args.push_str(&format!(
            " --wait-after {}",
            shell_words::quote(&live.release.to_string_lossy())
        ));
    }
    // The stand-in for `claude`, pinned through `AH_CLAUDE_BINARY`.
    let claude = probe_dir.join(format!("claude-{run}"));
    ah_test_process_tree::write_executable(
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

    let mut command = device_ah_with(device, options.host_names);
    // Before any positional prompt.
    let account_args: Vec<&str> =
        options.account.map(|account| vec!["--account", account]).unwrap_or_default();
    match &options.recording {
        None if options.passthrough_recording.is_some() => {
            let recording = options.passthrough_recording.as_ref().expect("checked");
            let session_id = format!("ses-remote-e2e-{run}");
            // The REST executor's command line (`AgentExecutor::get_agent_command`).
            command
                // The recorder's log, which `usage_session` reports from.
                .args(["--log-level", "info", "--log-file"])
                .arg(device.dir.path().join("recorder.log"))
                .args(["agent", "record", "--session-id", &session_id])
                .args(["--agent-software", "claude", "--repo"])
                .arg(&device.work)
                .args(["--passthrough", "--session-socket"])
                .arg(device.dir.path().join(format!("session-{run}.sock")))
                .arg("--headless")
                .arg("--out-file")
                .arg(recording)
                .args([
                    "--",
                    env!("CARGO_BIN_EXE_ah"),
                    "agent",
                    "start",
                    // Unsandboxed, as before SBP-M3 made `local` the default.
                    "--no-sandbox",
                    "--agent",
                    "claude",
                ])
                .args([
                    "--no-record",
                    "--non-interactive",
                    "--working-copy",
                    "in-place",
                    "--cwd",
                ])
                .arg(&device.work)
                .args(["--session-id", &session_id, "--prompt", "Say hello."]);
        }
        None if options.sandboxed => {
            // The default launch: `ah claude` sandboxes by default on Linux.
            command
                .args([
                    "claude",
                    "--no-record",
                    "--non-interactive",
                    "--working-copy",
                    "in-place",
                    "--cwd",
                ])
                .arg(&device.work)
                .args(&account_args)
                .arg("Say hello.");
        }
        None => {
            command
                .args([
                    "agent",
                    "start",
                    "--no-sandbox",
                    "--agent",
                    "claude",
                    "--no-record",
                    "--non-interactive",
                    "--working-copy",
                    "in-place",
                    "--cwd",
                ])
                .arg(&device.work)
                .args(&account_args)
                .args(&options.launch_account_args)
                .args(&options.extra_args)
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
            command.arg("claude");
            match &options.live_view {
                // Interactive, with the live viewer, whose log the test reads.
                Some(live) => {
                    command.env("AH_LOG_FILE", &live.log_file).env("RUST_LOG", "info");
                }
                None => {
                    command.args(["--non-interactive", "--no-viewer"]);
                }
            }
            if !options.monitoring {
                command.arg("--no-monitoring");
            }
            command
                .args(["--no-sandbox", "--working-copy", "in-place", "--cwd"])
                .arg(&device.work)
                .args(&account_args)
                .arg("Say hello.")
                .env("AH_RECORD_OUT_FILE", recording)
                .env("IN_AGENT_SHELL", "review");
            if !options.passthrough.is_empty() {
                command.arg("--").args(&options.passthrough);
            }
        }
    }
    command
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
    let (status, stdout, stderr) = match &options.live_view {
        Some(live) => {
            let (status, terminal) = run_with_live_view(command, live, log).await;
            // The terminal carries both of the launch's streams.
            (status, String::new(), terminal)
        }
        None => {
            let child = command.spawn().expect("spawn ah agent start");
            let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
                .await
                .unwrap_or_else(|_| {
                    panic!("ah agent start did not finish (log {})", log.path.display())
                })
                .expect("wait for ah");
            (
                output.status,
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        }
    };
    let report = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let launch = Launch {
        status,
        stdout,
        stderr,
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
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER)
            && env.get("ANTHROPIC_API_KEY").is_none(),
        "ANTHROPIC_AUTH_TOKEN is the placeholder (no ANTHROPIC_API_KEY, whose approval \
         prompt would stop an interactive Claude Code)",
    );
    for name in ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS {
        if let Some(value) = env.get(*name) {
            log.check(
                value == PLACEHOLDER,
                format!("credential variable {name} holds only the placeholder"),
            );
        }
    }
    // Decision Q104: the launch keeps Claude Code at the version it
    // started (the device's environment does not set the switch).
    log.check(
        env.get("DISABLE_AUTOUPDATER").and_then(Value::as_str) == Some("1"),
        "Claude Code runs with its auto-updater disabled (DISABLE_AUTOUPDATER=1)",
    );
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
    // Decision Q103: a refused connection is retried within the launch's
    // budget before the launch is refused, and the diagnostic says so.
    log.check(
        refused.stderr.contains("retried 4 times over 3.75 s"),
        "the diagnostic says the connection was retried",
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

/// Decision Q103: a proxy that is down when the launch starts and is back
/// (restarted on the same port) within the launch's retry budget serves the
/// launch; the agent's request is answered through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_launch_rides_out_a_proxy_restart() {
    let mut log = TestLog::new("e2e_remote_proxy_launch_rides_out_a_proxy_restart");
    let (_work, server, provider, mut proxy, mut device) = topology(&mut log).await;

    // A first launch caches the verified CA and the device token, so the
    // next one reaches the proxy only for its capture session.
    let ok = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        ok.status.success() && ok.report()["request"]["status"] == 200,
        format!("the first launch succeeds: {}", ok.describe()),
    );

    proxy.stop();
    let mut restart_log = TestLog::new("e2e_remote_proxy_launch_rides_out_a_proxy_restart-proxy");
    let started = std::time::Instant::now();
    let (relaunched, ()) = tokio::join!(
        launch(&mut device, &provider, LaunchOptions::default(), &mut log),
        async {
            sleep(Duration::from_millis(900)).await;
            proxy.spawn(&server, &provider, &mut restart_log).await;
        }
    );
    log.line(format!("relaunched in {:?}", started.elapsed()));
    log.check(
        relaunched.status.success() && relaunched.report()["request"]["status"] == 200,
        format!(
            "the launch is served once the proxy is back: {}",
            relaunched.describe()
        ),
    );
    // Not vacuous: the launch reached the proxy while it was down, and its
    // retries are in `ah`'s log (wherever under the device it writes it) or
    // on its stderr.
    let logged = relaunched.stderr.contains("transient connection failure; retrying")
        || files_under(&[device.dir.path()]).iter().any(|path| {
            std::fs::read_to_string(path)
                .is_ok_and(|text| text.contains("transient connection failure; retrying"))
        });
    log.check(logged, "the launch's retries are logged");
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

/// RAR-AREQ6, decision Q119 (issue 2026-11-13 "a launch that resumes a
/// native agent session gets a fresh account"): the default recorded launch
/// (`ah claude ... -- --resume U`, as the Manager's fork measurement runs
/// it) names the conversation it continues to the proxy, and the proxy binds
/// the launch to the account that served the conversation, not to the one
/// its selection prefers (the proxy host's configured default).
///
/// The proxy's conversation record is seeded on disk, in the format and at
/// the path the proxy writes it (`llm_api_proxy::remote::capture`), because
/// the stand-in agent does not send Claude Code's conversation header; the
/// proxy-side test `a_continued_native_conversation_keeps_the_account_that_served_it`
/// covers how the record is written from real requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_recorded_resume_keeps_the_conversations_account() {
    use sha2::Digest as _;
    const CONVERSATION: &str = "4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11";

    let mut log = TestLog::new("e2e_remote_proxy_recorded_resume_keeps_the_conversations_account");
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let records = proxy.state_dir.join("native-session-affinity");
    std::fs::create_dir_all(&records).expect("record dir");
    let record = records.join(format!(
        "{}.json",
        hex::encode(sha2::Sha256::digest(format!("claude:{CONVERSATION}")))
    ));
    std::fs::write(
        &record,
        serde_json::json!({
            "native_session_id": CONVERSATION,
            "agent": "claude",
            "account": HOST_TEAM_ACCOUNT,
            "updated_at": chrono::Utc::now(),
        })
        .to_string(),
    )
    .expect("seed the conversation record");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600))
            .expect("record mode");
    }

    let recording = device.dir.path().join("session.ahr");
    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            recording: Some(recording),
            passthrough: vec!["--resume".to_string(), CONVERSATION.to_ascii_uppercase()],
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        run.status.success() && run.report()["request"]["status"] == 200,
        format!(
            "the resumed launch's agent reached the provider: {}",
            run.describe()
        ),
    );
    log.check(
        provider.seen().len() == 1
            && provider.seen()[0].header_values("x-api-key") == vec![HOST_TEAM_KEY.to_string()],
        "the provider saw the request with the conversation's account's key, not the default's",
    );
    let issued: Vec<Value> = files_under(&[&proxy.state_dir.join("capture-sessions")])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "session.json"))
        .filter_map(|path| serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok())
        .collect();
    log.check(
        issued.len() == 1
            && issued[0]["account"] == HOST_TEAM_ACCOUNT
            && issued[0]["account_source"] == "native_session_affinity",
        format!("the one capture session is bound by the conversation record: {issued:?}"),
    );
    let replay: Vec<Value> = files_under(&[&device.relay_out])
        .into_iter()
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name == llm_api_proxy::remote::relay::CAPTURE_SESSION_REQUEST_FILE_NAME
            })
        })
        .filter_map(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok())
        .collect();
    log.line(format!("relay capture-session requests: {replay:?}"));
    log.check(
        !replay.is_empty()
            && replay.iter().all(|request| request.to_string().contains(CONVERSATION)),
        "the relay's re-registration request names the conversation too",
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

/// Whether the Linux namespace sandbox can run here (it needs unprivileged
/// user namespaces and a delegated cgroup), probed with the real tool as the
/// repository's other sandboxed-launch tests do
/// (`agent_launch_developer_caches.rs`).
fn sandbox_available() -> Result<(), String> {
    // Probed in an empty scratch directory with its own cache root: from
    // the test's working directory (inside the agent-harbor checkout) the
    // probe prepared a Git worktree of the checkout in the developer's
    // `~/.cache/ah/git-worktrees`, which a killed probe left behind.
    let scratch = tempfile::tempdir().map_err(|error| format!("scratch directory: {error}"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["sandbox", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .reliable_output()
        .map_err(|error| format!("`ah sandbox` cannot be run: {error}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .last()
            .unwrap_or_default()
            .to_string())
    }
}

/// The default launch (`ah claude`, sandboxed by default on Linux) routes the
/// agent through the remote proxy. The relay runs inside the namespace
/// sandbox with the agent, as the local capture wrapper does; the sandbox's
/// egress allowlist admits the proxy, and a proxy on the host's loopback (this
/// test's topology) is reached at the sandbox's slirp gateway for its one
/// port, the mechanism every host-loopback LLM endpoint uses
/// (`llm_endpoint_host_loopback_ports`). The relay still verifies the proxy's
/// certificate for the URL's own host.
///
/// @tag sandbox
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_works_under_default_linux_sandbox() -> anyhow::Result<()> {
    if let Err(reason) = sandbox_available() {
        let reason = format!(
            "the local sandbox cannot start on this host ({reason}). Runs on a Linux host \
             with unprivileged user namespaces and a delegated cgroup."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("e2e_remote_proxy_works_under_default_linux_sandbox");
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;

    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            sandboxed: true,
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        run.status.success(),
        format!("the sandboxed launch succeeds: {}", run.describe()),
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
            "the sandboxed agent's request reached the provider: {}",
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

    // ---- the relay ran in the sandbox, behind the sandbox's own route ----
    let launcher: Value = files_under(&[&device.relay_out])
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "launcher.json"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    log.line(format!("relay launcher.json: {launcher}"));
    log.check(
        launcher["mode"] == "remote-relay"
            && launcher["remote_proxy"] == proxy.url()
            && launcher["remote_proxy_dial"] == format!("10.0.2.2:{}", proxy.port),
        format!("the relay dialled the proxy at the sandbox's gateway for its port: {launcher}"),
    );
    let ancestors = report["ancestors"].as_array().cloned().unwrap_or_default();
    log.line(format!(
        "ancestors: {:?}",
        ancestors
            .iter()
            .map(|a| (a["pid"].clone(), a["cmdline"].clone()))
            .collect::<Vec<_>>()
    ));
    log.check(
        ancestors.iter().any(|ancestor| {
            let cmdline = ancestor["cmdline"].to_string();
            cmdline.contains("raw-tls-mitm-launch") && cmdline.contains("--remote-proxy")
        }),
        "the agent runs under the device relay",
    );
    // The relay unlinked the credential FIFO (and its directory) from inside
    // the sandbox, before it started the agent (`read_credential_fifo`); the
    // host sees it gone, so the unlink reached the real directory and not a
    // sandbox-private copy of it.
    let leftover: Vec<String> = std::fs::read_dir(&device.relay_out)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| {
                    name.starts_with(llm_api_proxy::remote::relay::CREDENTIAL_FIFO_DIR_PREFIX)
                })
                .collect()
        })
        .unwrap_or_default();
    log.check(
        device.relay_out.is_dir() && leftover.is_empty(),
        format!("the credential FIFO directory is gone from the relay directory: {leftover:?}"),
    );

    // ---- the agent holds only the placeholder ----
    let token = device.cached_token().expect("ah cached a device token");
    let env = report["env"].as_object().cloned().unwrap_or_default();
    log.check(
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER)
            && env.get("ANTHROPIC_API_KEY").is_none(),
        "ANTHROPIC_AUTH_TOKEN is the placeholder (no ANTHROPIC_API_KEY, whose approval \
         prompt would stop an interactive Claude Code)",
    );
    for name in ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS {
        if let Some(value) = env.get(*name) {
            log.check(
                value == PLACEHOLDER,
                format!("credential variable {name} holds only the placeholder"),
            );
        }
    }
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
        // In the sandbox's PID namespace the agent's ancestors are the relay
        // and the sandbox's own processes; none of them may carry it either.
        if secret != OPERATOR_KEY {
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
        for file in files_under(&[&device.home, &device.work, &device.relay_out]) {
            if secret == OPERATOR_KEY && file == run.report_path {
                continue;
            }
            let text =
                String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned();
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
    Ok(())
}

/// The name the device knows the proxy host by in the FC8 tests
/// ([`sandboxed_launch_on_a_proxy_named_by_this_hosts_name_service`]): one
/// only this host's name service resolves (`.test` is reserved, RFC 6761
/// § 6.2, so it never reaches a real resolver as a real name).
const HOST_RESOLVED_NAME: &str = "remote-llm-proxy.test";

/// FC8, decision Q93: the default sandboxed launch (`ah claude`) reaches a
/// proxy the device knows by a name only this host's name service resolves,
/// as an enrolled device knows its proxy host by a `.local` mDNS name. Before
/// Q93 the sandbox admitted the proxy by name and left the relay, inside it,
/// to resolve the name itself: here that answered with the sandbox's own
/// loopback (in production, with nothing, or with an address the egress
/// firewall had never admitted), so the relay answered the agent's request
/// `502 Bad Gateway` and the launch failed; `--no-sandbox` worked. Now `ah`
/// resolves the name on this host, and the relay dials that address (here
/// this host's loopback, so the sandbox's gateway for the proxy's one port).
///
/// The sandbox stays as narrow as it was: from inside it, the agent cannot
/// open a connection to the simulated provider or to the server on this
/// host's loopback, only to the proxy's port.
///
/// @tag sandbox
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_named_by_this_hosts_name_service_works_under_default_linux_sandbox()
-> anyhow::Result<()> {
    sandboxed_launch_on_a_proxy_named_by_this_hosts_name_service(
        "e2e_remote_proxy_named_by_this_hosts_name_service_works_under_default_linux_sandbox",
        std::net::Ipv4Addr::LOCALHOST,
    )
    .await
}

/// FC8, decision Q93, as on an enrolled device: the name resolves on this
/// host to an address of another interface than the loopback (in the fleet,
/// the proxy host's LAN address; here one of this host's own, which the
/// sandbox reaches through its uplink as it would a LAN host). The relay
/// dials that address, and the sandbox admits it for the proxy's port only:
/// another service listening on the same address stays out of the agent's
/// reach, as do the provider and the server on this host's loopback.
///
/// @tag sandbox
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_named_by_this_hosts_name_service_at_a_non_loopback_address_works_under_default_linux_sandbox()
-> anyhow::Result<()> {
    let Some(address) = host_names::non_loopback_host_ipv4() else {
        ci_skip_tracker::skip!(
            "this host has no non-loopback IPv4 address for the sandbox to reach the proxy at \
             through its uplink"
        );
    };
    sandboxed_launch_on_a_proxy_named_by_this_hosts_name_service(
        "e2e_remote_proxy_named_by_this_hosts_name_service_at_a_non_loopback_address_works_under_default_linux_sandbox",
        address,
    )
    .await
}

/// The FC8 tests: the default sandboxed launch, `ah` resolving
/// [`HOST_RESOLVED_NAME`] to `address` with a private name service the
/// sandbox's own resolver does not see, and the proxy listening there.
async fn sandboxed_launch_on_a_proxy_named_by_this_hosts_name_service(
    test: &str,
    address: std::net::Ipv4Addr,
) -> anyhow::Result<()> {
    let names = HostNames::new(&[(HOST_RESOLVED_NAME, address.into())]);
    if let Err(reason) = sandbox_available_under(&names, Path::new(env!("CARGO_BIN_EXE_ah"))).await
    {
        let reason = format!(
            "the local sandbox cannot start under a private name service on this host \
             ({reason}). Runs on a Linux host with unprivileged user namespaces (nested), \
             `unshare` and a delegated cgroup."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let mut provider = Provider::start(work.path()).await;
    let proxy = Proxy::start_at(
        &server,
        &provider,
        work.path(),
        HOST_RESOLVED_NAME,
        address.into(),
        &mut log,
    )
    .await;
    // Another service on the proxy's address, which the sandbox must not
    // reach (only the proxy's port is admitted).
    let other_service = std::net::TcpListener::bind((address, 0)).expect("other service");
    let other_service_addr = other_service.local_addr().expect("other service addr");
    let mut device = Device::new(&server);
    device.write_config(&server, Some(&proxy.url()), None);
    let gateway = sandbox_core::SLIRP_HOST_ADDR;
    let server_port = reqwest::Url::parse(&server.url())
        .ok()
        .and_then(|url| url.port())
        .expect("server port");
    // Where the relay dials the proxy from inside the sandbox: the gateway
    // for a proxy on this host's loopback, else the resolved address.
    let proxy_addr = if address.is_loopback() {
        std::net::SocketAddr::new(gateway.into(), proxy.port)
    } else {
        std::net::SocketAddr::new(address.into(), proxy.port)
    };
    let provider_addr = std::net::SocketAddr::new(gateway.into(), provider.addr.port());
    let server_addr = std::net::SocketAddr::new(gateway.into(), server_port);
    let mut unreachable = vec![
        ("the simulated provider", provider_addr),
        ("the server", server_addr),
    ];
    if !address.is_loopback() {
        unreachable.push(("another service on the proxy's address", other_service_addr));
    }

    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            sandboxed: true,
            host_names: Some(&names),
            connect_probes: std::iter::once(proxy_addr)
                .chain(unreachable.iter().map(|(_, addr)| *addr))
                .collect(),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    let report = run.report().clone();
    log.check(
        report["request"]["status"] == 200
            && report["request"]["body"]
                .as_str()
                .is_some_and(|body| body.contains(PROVIDER_BODY)),
        format!(
            "the sandboxed agent's request reached the provider through the relay (before \
             Q93: 502 Bad Gateway): {}",
            report["request"]
        ),
    );
    log.check(
        run.status.success(),
        format!("the sandboxed launch succeeds: {}", run.describe()),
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
    let launcher: Value = files_under(&[&device.relay_out])
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "launcher.json"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    log.line(format!("relay launcher.json: {launcher}"));
    log.check(
        launcher["mode"] == "remote-relay"
            && launcher["remote_proxy"] == proxy.url()
            && launcher["remote_proxy_dial"] == proxy_addr.to_string(),
        format!(
            "the relay dialled {proxy_addr}, where this host resolved {HOST_RESOLVED_NAME} to \
             ({address}), and verified the proxy for its name: {launcher}"
        ),
    );

    // ---- the sandbox admits the proxy's port and nothing else ----
    let connects = report["connects"].clone();
    log.line(format!(
        "direct connections from inside the sandbox: {connects}"
    ));
    log.check(
        connects[proxy_addr.to_string()] == "connected",
        format!("the probe reaches the one admitted port, the proxy's: {connects}"),
    );
    for (label, addr) in unreachable {
        log.check(
            connects[addr.to_string()]
                .as_str()
                .is_some_and(|result| result.starts_with("error:")),
            format!("the sandboxed agent cannot connect to {label} at {addr}: {connects}"),
        );
    }
    log.check(
        provider.accepted() == 1,
        format!(
            "the provider accepted only the proxy's one connection: {}",
            provider.accepted()
        ),
    );
    let token = device.cached_token().expect("ah cached a device token");
    for (label, secret) in [
        ("the device token", token.as_str()),
        ("the proxy-host key", HOST_CLAUDE_KEY),
    ] {
        log.check(
            !report["env"].to_string().contains(secret)
                && !run.stdout.contains(secret)
                && !run.stderr.contains(secret),
            format!("neither the agent's environment nor ah's output carries {label}"),
        );
    }
    drop(other_service);
    Ok(())
}

/// `--account` in remote mode names an account of the proxy host's registry
/// (decision Q2): it travels in the capture-session request and is resolved
/// there, never against the device's registry.
///
/// First the device's registry holds no account at all, so resolving the name
/// on the device would fail the launch; a name the proxy host does not hold
/// fails it before the agent starts. Then the device's registry gets an
/// account of the same name with a key of its own: neither a launch naming it
/// nor a continuation of a session bound to an account the device lacks may
/// resolve, re-bind to or copy anything of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_account_resolved_on_proxy_host() {
    let mut log = TestLog::new("e2e_remote_proxy_account_resolved_on_proxy_host");
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let last_key = |provider: &mut Provider| -> Vec<String> {
        provider
            .seen()
            .last()
            .map(|seen| seen.header_values("x-api-key"))
            .unwrap_or_default()
    };

    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            account: Some(HOST_TEAM_ACCOUNT),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        run.status.success() && run.report()["request"]["status"] == 200,
        format!(
            "the launch naming a proxy-host-only account succeeds: {}",
            run.describe()
        ),
    );
    let seen: Vec<Vec<String>> =
        provider.seen().iter().map(|seen| seen.header_values("x-api-key")).collect();
    log.check(
        seen == vec![vec![HOST_TEAM_KEY.to_string()]],
        format!("the provider received that account's key, not the host default's: {seen:?}"),
    );
    let env = run.report()["env"].as_object().cloned().unwrap_or_default();
    log.check(
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER)
            && env.values().all(|value| {
                let value = value.as_str().unwrap_or_default();
                !value.contains(HOST_TEAM_KEY) && !value.contains(HOST_CLAUDE_KEY)
            }),
        "the agent holds only the placeholder",
    );
    let sessions: Vec<Value> = files_under(&[&proxy.state_dir.join("capture-sessions")])
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok())
        .filter(|record: &Value| record.get("capture_session_id").is_some())
        .collect();
    log.check(
        sessions.len() == 1 && sessions[0]["account"] == HOST_TEAM_ACCOUNT,
        format!("the proxy recorded the capture session under that account: {sessions:?}"),
    );

    // ---- negative control: an account the proxy does not have ----
    let before = provider.accepted();
    let refused = launch(
        &mut device,
        &provider,
        LaunchOptions {
            account: Some("nobody-on-the-proxy"),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        !refused.status.success(),
        format!(
            "a launch naming an account unknown to the proxy fails: {}",
            refused.describe()
        ),
    );
    log.check(
        refused.stderr.contains(&proxy.url()),
        "the diagnostic names the proxy that refused the account",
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

    // ---- the device's registry holds an account of the same name ----
    let device_credentials = device.ah_home.join("credentials");
    {
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(device_credentials.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load device registry");
        let account = ah_credentials::Account::new(
            HOST_TEAM_ACCOUNT.to_string(),
            ah_credentials::AgentSoftware::Claude,
        );
        registry.add_account(account.clone()).await.expect("add device account");
        registry.save().await.expect("save device registry");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "ANTHROPIC_API_KEY": DEVICE_TEAM_KEY }),
            None,
            None,
        )
        .await
        .expect("write device account credentials");
    }
    let named = launch(
        &mut device,
        &provider,
        LaunchOptions {
            account: Some(HOST_TEAM_ACCOUNT),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        named.status.success() && named.report()["request"]["status"] == 200,
        format!(
            "the launch naming an account both registries hold succeeds: {}",
            named.describe()
        ),
    );
    log.check(
        last_key(&mut provider) == vec![HOST_TEAM_KEY.to_string()],
        format!(
            "the provider received the proxy host's key for it, not the device's: {:?}",
            last_key(&mut provider)
        ),
    );

    // ---- a continuation is not re-bound against the device's registry ----
    // A daemon session row bound to an account the device does not hold. A
    // local launch would re-bind the continuation from the device's registry
    // (switching it to the device's `HOST_TEAM_ACCOUNT`); a remote-mode launch
    // leaves the persisted binding alone.
    const PERSISTED_ACCOUNT: &str = "proxy-bound-account";
    let session_id = format!("ses-remote-e2e-{}", device.launches + 1);
    let db_path = device.ah_home.join("daemon.sqlite");
    let tenant = ah_local_db::TenantContext::default();
    {
        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await
                .expect("open the device's daemon database");
        ah_local_db::test_insert_minimal_session_row(
            db.pool(),
            &session_id,
            tenant.org_id().as_str(),
        )
        .await
        .expect("session row");
        let mut affinity = ah_domain_types::SessionAccountAffinity::default();
        affinity.bind(
            PERSISTED_ACCOUNT,
            None,
            ah_domain_types::AccountLineageReason::Initial,
            1,
        );
        let written = ah_local_db::SessionStore::new(db.pool(), &tenant)
            .record_account_affinity(&session_id, &affinity)
            .await
            .expect("record affinity");
        assert!(written, "the session row holds the persisted binding");
    }
    let continued = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        continued.status.success() && continued.report()["request"]["status"] == 200,
        format!(
            "the continuation of a session bound to an account the device lacks succeeds: {}",
            continued.describe()
        ),
    );
    log.check(
        last_key(&mut provider) == vec![HOST_CLAUDE_KEY.to_string()],
        format!(
            "the continuation used the proxy host's default account: {:?}",
            last_key(&mut provider)
        ),
    );
    let affinity = {
        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the device's daemon database");
        ah_local_db::SessionStore::new(db.pool(), &tenant)
            .account_affinity(&session_id)
            .await
            .expect("read affinity")
            .expect("the session row")
    };
    log.check(
        affinity.associated_account.as_deref() == Some(PERSISTED_ACCOUNT)
            && affinity.account_lineage.len() == 1,
        format!("the persisted binding was not re-bound from the device's registry: {affinity:?}"),
    );

    // ---- the device's log names the account each launch got ----
    // Spec § Affinity, the operator's log: one line per launch, when its
    // capture session is opened, joining the AH session id to the capture
    // session and the account the proxy host chose, with why. The launch
    // runs in the `ah` process, which logs to `agent-harbor.log`.
    let device_log: String = files_under(&[&device.home])
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("agent-harbor") && name.contains(".log"))
        })
        .map(|path| strip_ansi(&std::fs::read_to_string(path).unwrap_or_default()))
        .collect();
    let issued: Vec<Value> = files_under(&[&proxy.state_dir.join("capture-sessions")])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "session.json"))
        .filter_map(|path| serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok())
        .collect();
    log.check(
        issued.len() == 3,
        format!("three launches opened capture sessions: {issued:?}"),
    );
    for record in &issued {
        let id = record["capture_session_id"].as_str().unwrap_or("<missing>");
        // The account and reason as issued: `session.json` follows a later
        // switch, the session's `account_selected` event does not.
        let selected: Value = std::fs::read_to_string(
            proxy.state_dir.join("capture-sessions").join(id).join("events.jsonl"),
        )
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["event"] == "account_selected")
        .unwrap_or(Value::Null);
        let field =
            |name: &str, value: &Value| format!("{name}={}", value.as_str().unwrap_or("<missing>"));
        let fields = [
            field("ah_session_id", &record["ah_session_id"]),
            format!("capture_session_id={id}"),
            "agent=claude".to_string(),
            field("account", &selected["account"]),
            field("selection_reason", &selected["reason"]),
        ];
        let lines = device_log
            .lines()
            .filter(|line| line.contains("the remote LLM proxy bound the launch to an account"))
            .filter(|line| fields.iter().all(|field| line.split(' ').any(|word| word == field)))
            .count();
        log.check(
            lines == 1,
            format!("the device's log has one launch line with {fields:?}"),
        );
    }
    log.check(
        !device_log.contains(HOST_CLAUDE_KEY) && !device_log.contains(HOST_TEAM_KEY),
        "the device's log carries no account key",
    );

    // ---- nothing of the device's account reached the agent or the relay ----
    for launched in [&named, &continued] {
        let env = launched.report()["env"].as_object().cloned().unwrap_or_default();
        log.check(
            env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER)
                && env
                    .values()
                    .all(|value| !value.as_str().unwrap_or_default().contains(DEVICE_TEAM_KEY)),
            "the agent holds only the placeholder, never the device registry's key",
        );
        log.check(
            !launched.stdout.contains(DEVICE_TEAM_KEY)
                && !launched.stderr.contains(DEVICE_TEAM_KEY),
            "ah's output does not carry the device registry's key",
        );
    }
    for file in files_under(&[
        &device.home,
        &device.work,
        &device.relay_out,
        &device.ah_home,
    ]) {
        if file.starts_with(&device_credentials) {
            continue;
        }
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned();
        log.check(
            !text.contains(DEVICE_TEAM_KEY),
            format!(
                "{} does not carry the device registry's key",
                file.display()
            ),
        );
    }
}

/// The capture-session record of the launch the AH session `ah_session_id`
/// opened, and the `account_selected` event it logged when it was issued.
fn capture_session_of(proxy: &Proxy, ah_session_id: &str) -> (Value, Value) {
    let record: Value = files_under(&[&proxy.state_dir.join("capture-sessions")])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "session.json"))
        .filter_map(|path| serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok())
        .find(|record: &Value| record["ah_session_id"] == ah_session_id)
        .unwrap_or_else(|| panic!("the proxy holds a capture session of {ah_session_id}"));
    let id = record["capture_session_id"].as_str().expect("capture_session_id").to_string();
    let selected = std::fs::read_to_string(
        proxy.state_dir.join("capture-sessions").join(id).join("events.jsonl"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .find(|event| event["event"] == "account_selected")
    .unwrap_or(Value::Null);
    (record, selected)
}

/// The launcher flags the `agents[]` entry of a launch request carries for its
/// account choice: the entry is deserialized as the REST server deserializes
/// it, and the flags come from the one rule the REST executor and the local
/// launch path share (`AgentChoice::account_choice`, `AccountChoice::cli_args`).
fn account_flags_of_request(settings: Value) -> Vec<String> {
    let entry: ah_domain_types::AgentChoice = serde_json::from_value(json!({
        "type": "claude",
        "version": "latest",
        "count": 1,
        "settings": settings,
    }))
    .expect("an agents[] entry");
    entry.account_choice().expect("a valid account choice").cli_args()
}

/// ACCP-AREQ2 through the real remote proxy and the real server (the provider
/// simulated, as in the rest of this file): a launch whose `agents[]` entry
/// names an account in `settings.account` binds the capture session to that
/// account (`selection_reason` `named`) and the provider sees that account's
/// credential; a launch with no account choice binds the scored selection's
/// account (and the default strategy, by either of its names, carries no flag, so
/// it is that launch), which is not the named one here (the proxy host's configured default is
/// [`HOST_CLAUDE_ACCOUNT`], which the scored selection prefers); and a named
/// account the proxy host does not hold is refused, the session starting on
/// no other account.
///
/// Vacuity guard: two enrolled accounts with different credentials, the scored
/// selection preferring the one the named launch does not name; every
/// assertion is on the credential the provider saw (counted outside the code
/// under test).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_launch_account_choice() {
    let mut log = TestLog::new("e2e_remote_proxy_launch_account_choice");
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let last_key = |provider: &mut Provider| -> Vec<String> {
        provider
            .seen()
            .last()
            .map(|seen| seen.header_values("x-api-key"))
            .unwrap_or_default()
    };

    // The request names an account: the flags are `--account NAME`.
    let named_flags =
        account_flags_of_request(json!({ "model": "sonnet", "account": HOST_TEAM_ACCOUNT }));
    log.check(
        named_flags == ["--account", HOST_TEAM_ACCOUNT],
        format!("the request's account becomes --account: {named_flags:?}"),
    );
    let named = launch(
        &mut device,
        &provider,
        LaunchOptions {
            launch_account_args: named_flags,
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        named.status.success() && named.report()["request"]["status"] == 200,
        format!(
            "the launch naming an account succeeds: {}",
            named.describe()
        ),
    );
    log.check(
        last_key(&mut provider) == vec![HOST_TEAM_KEY.to_string()],
        format!(
            "the provider saw the named account's credential: {:?}",
            last_key(&mut provider)
        ),
    );
    let (record, selected) =
        capture_session_of(&proxy, &format!("ses-remote-e2e-{}", device.launches));
    log.check(
        record["account"] == HOST_TEAM_ACCOUNT
            && selected["account"] == HOST_TEAM_ACCOUNT
            && selected["reason"] == "named",
        format!(
            "the capture session is bound to the named account, reason named: {record} {selected}"
        ),
    );

    // The default strategy, by either of its names, adds no flag: it launches
    // as a launch with no account choice does.
    for (label, settings) in [
        ("no choice", json!({ "model": "sonnet" })),
        (
            "balanced",
            json!({ "model": "sonnet", "accountsStrategy": "balanced" }),
        ),
        (
            "auto",
            json!({ "model": "sonnet", "accountsStrategy": "auto" }),
        ),
    ] {
        let flags = account_flags_of_request(settings);
        log.check(flags.is_empty(), format!("{label} adds no flag: {flags:?}"));
    }

    // No account choice: the scored selection's account, which is the host's
    // default, not the named one. (One launch is enough: the proxy counts a
    // capture session as live load on its account for half an hour, so a third
    // launch would move to the other account for a reason that has nothing to
    // do with the choice.)
    let unchosen = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        unchosen.status.success() && unchosen.report()["request"]["status"] == 200,
        format!(
            "the launch with no account choice succeeds: {}",
            unchosen.describe()
        ),
    );
    log.check(
        last_key(&mut provider) == vec![HOST_CLAUDE_KEY.to_string()],
        format!(
            "the launch with no account choice ran on the scored selection's account, not the \
             named one: {:?}",
            last_key(&mut provider)
        ),
    );
    let (record, selected) =
        capture_session_of(&proxy, &format!("ses-remote-e2e-{}", device.launches));
    log.check(
        record["account"] == HOST_CLAUDE_ACCOUNT
            && selected["account"] == HOST_CLAUDE_ACCOUNT
            && selected["reason"] == "policy",
        format!("that capture session is bound by the scored selection: {record} {selected}"),
    );

    // ---- negative control: a named account the proxy host does not hold ----
    let before = provider.accepted();
    let sessions_before = capture_session_count(&proxy);
    let refused = launch(
        &mut device,
        &provider,
        LaunchOptions {
            launch_account_args: account_flags_of_request(
                json!({ "model": "sonnet", "account": "nobody-on-the-proxy" }),
            ),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        !refused.status.success(),
        format!(
            "a launch naming an unknown account fails: {}",
            refused.describe()
        ),
    );
    log.check(
        refused.stderr.contains("remote_proxy_account_not_found"),
        format!(
            "the refusal is remote_proxy_account_not_found: {}",
            refused.stderr
        ),
    );
    log.check(
        refused.report.is_none() && !refused.report_path.exists(),
        "the agent never started, on that account or another",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == before && capture_session_count(&proxy) == sessions_before,
        "the refused launch caused no provider request and opened no capture session",
    );

    // ---- the account as `ah accounts list` prints it (`<agent>:<name>`) ----
    // Issue 2026-11-14 (a launch with the label `ah accounts list` prints
    // fails with an opaque remote-proxy 400): the label reaches the proxy
    // host as the bare name, and the capture session is bound to it.
    let labelled = launch(
        &mut device,
        &provider,
        LaunchOptions {
            launch_account_args: vec![
                "--account".to_string(),
                format!("claude:{HOST_TEAM_ACCOUNT}"),
            ],
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        labelled.status.success() && labelled.report()["request"]["status"] == 200,
        format!(
            "the launch naming the account by its label succeeds: {}",
            labelled.describe()
        ),
    );
    log.check(
        last_key(&mut provider) == vec![HOST_TEAM_KEY.to_string()],
        format!(
            "the provider saw the labelled account's credential: {:?}",
            last_key(&mut provider)
        ),
    );
    let (record, selected) =
        capture_session_of(&proxy, &format!("ses-remote-e2e-{}", device.launches));
    log.check(
        record["account"] == HOST_TEAM_ACCOUNT
            && selected["account"] == HOST_TEAM_ACCOUNT
            && selected["reason"] == "named",
        format!("the capture session is bound to the bare name: {record} {selected}"),
    );

    // A label of an account that cannot serve the launched agent is refused
    // on the device, saying why, before any capture session is opened.
    let before = provider.accepted();
    let sessions_before = capture_session_count(&proxy);
    let foreign = launch(
        &mut device,
        &provider,
        LaunchOptions {
            launch_account_args: vec![
                "--account".to_string(),
                format!("gemini:{HOST_TEAM_ACCOUNT}"),
            ],
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        !foreign.status.success()
            && foreign.stderr.contains("names a gemini account")
            && foreign.stderr.contains("needs a claude account"),
        format!(
            "a label of another agent's account is refused, naming both agents: {}",
            foreign.stderr
        ),
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        foreign.report.is_none()
            && provider.accepted() == before
            && capture_session_count(&proxy) == sessions_before,
        "the refused label caused no provider request and opened no capture session",
    );
}

/// RLP-AREQ6 (`specs/Remote-LLM-Proxy-Account-Selection.md` § The portable
/// policy): a remote-mode launch from a repository whose LLM policy admits
/// only the proxy host's team account is served, by that account — not by
/// the host's configured default, which an ungoverned launch prefers — and
/// when the policy admits no account of the proxy host the launch fails
/// with the policy error before the agent starts and before any provider
/// request. The device itself holds no permitted account (a local launch
/// would fail closed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_serves_a_governed_session_within_its_policy() {
    let mut log = TestLog::new("e2e_remote_proxy_serves_a_governed_session_within_its_policy");
    let (_work, _server, mut provider, _proxy, mut device) = topology(&mut log).await;
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&device.work)
        .status()
        .expect("git init");
    assert!(git.success(), "git init the device's working copy");
    let policy_file = device.work.join(".agents").join("config.toml");
    std::fs::create_dir_all(policy_file.parent().expect("parent")).expect("mkdir .agents");
    std::fs::write(
        &policy_file,
        format!("[repo.llm-policy]\nallowed-accounts = [\"{HOST_TEAM_ACCOUNT}\"]\n"),
    )
    .expect("repository policy");

    // Vacuity guard: without the policy the host's default would serve.
    let governed = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        governed.status.success() && governed.report()["request"]["status"] == 200,
        format!("the governed launch is served: {}", governed.describe()),
    );
    let seen: Vec<Vec<String>> =
        provider.seen().iter().map(|seen| seen.header_values("x-api-key")).collect();
    log.check(
        seen == vec![vec![HOST_TEAM_KEY.to_string()]],
        format!("the provider saw only the permitted account's key: {seen:?}"),
    );

    // A policy no proxy-host account satisfies: refused, nothing upstream.
    std::fs::write(
        &policy_file,
        "[repo.llm-policy]\nallowed-accounts = [\"nobody-on-the-proxy\"]\n",
    )
    .expect("repository policy");
    let before = provider.accepted();
    let refused = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        !refused.status.success() && refused.report.is_none(),
        format!(
            "the launch fails before the agent starts: {}",
            refused.describe()
        ),
    );
    log.check(
        refused.stderr.contains("disjoint-repository-llm-policy"),
        "the diagnostic is the policy error",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == before,
        "the refused launch caused no provider request",
    );
}

/// Run `ah --json servers proxy register` on `device` (no `--server`: the
/// `[llm-proxy] server` the launches use) and return its exit status and
/// parsed JSON output.
async fn register(device: &Device, log: &mut TestLog) -> (std::process::ExitStatus, Value) {
    let output = timeout(
        STEP_TIMEOUT,
        device_ah(device)
            .args(["--json", "servers", "proxy", "register"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("ah servers proxy register finished")
    .expect("run ah servers proxy register");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.line(format!(
        "register: {}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    (
        output.status,
        serde_json::from_str(&stdout).unwrap_or(Value::Null),
    )
}

/// Decision Q28 end to end with the real binaries: `ah servers proxy
/// register` stores the device's token where launches read it; a launch then
/// uses exactly that token and mints none; revoking it makes every launch
/// fail with a diagnostic (no second token is minted); registering again
/// heals the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_launch_uses_registered_token_and_revocation_holds() {
    let mut log =
        TestLog::new("e2e_remote_proxy_launch_uses_registered_token_and_revocation_holds");
    let (_work, server, provider, _proxy, mut device) = topology(&mut log).await;

    // ---- register ----
    let (status, registered) = register(&device, &mut log).await;
    log.check(status.success(), "ah servers proxy register succeeds");
    let token_id = registered["token_id"].as_str().unwrap_or_default().to_string();
    log.check(!token_id.is_empty(), "register reports the token id");
    log.check(
        registered.get("token").is_none(),
        "register does not print the token value",
    );
    let stored = device.cached_token().unwrap_or_default();
    log.check(
        stored.starts_with("ahpx_"),
        "the token is in the device token store",
    );
    let tokens = server.device_tokens().await;
    log.check(
        tokens.len() == 1 && tokens[0]["token_id"] == token_id.as_str(),
        format!(
            "the server issued exactly the registered token: {} rows",
            tokens.len()
        ),
    );

    // ---- launches use it and mint nothing ----
    for round in 1..=2 {
        let run = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
        log.check(
            run.status.success() && run.report()["request"]["status"] == 200,
            format!("launch {round} succeeds: {}", run.describe()),
        );
        let tokens = server.device_tokens().await;
        log.check(
            tokens.len() == 1 && tokens[0]["token_id"] == token_id.as_str(),
            format!("launch {round} minted no token: {} rows", tokens.len()),
        );
        log.check(
            device.cached_token().as_deref() == Some(stored.as_str()),
            format!("launch {round} kept the registered token in the store"),
        );
        log.check(
            !run.stdout.contains(&stored) && !run.stderr.contains(&stored),
            format!("launch {round} does not print the token"),
        );
    }
    let accepted = provider.accepted();

    // ---- revoked: launches fail with a diagnostic, nothing is minted ----
    let (status, body) = server
        .call(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id}"),
            None,
        )
        .await;
    log.check(status == 200, format!("revoke: {body}"));
    for round in 1..=2 {
        let refused = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
        log.check(
            !refused.status.success(),
            format!(
                "launch {round} after the revocation fails: {}",
                refused.describe()
            ),
        );
        log.check(
            refused.stderr.contains(&token_id)
                && refused.stderr.contains("ah servers proxy register"),
            format!("launch {round}'s diagnostic names the token and the remedy"),
        );
        log.check(
            refused.report.is_none(),
            format!("launch {round}: the agent never started"),
        );
        log.check(
            server.device_tokens().await.len() == 1,
            format!("launch {round} minted no second token"),
        );
    }
    log.check(
        provider.accepted() == accepted,
        "the refused launches caused no provider connection",
    );

    // ---- registering again heals the device ----
    let (status, again) = register(&device, &mut log).await;
    log.check(status.success(), "registering again succeeds");
    log.check(
        again["replaced"]["token_id"] == token_id.as_str(),
        format!("it reports the replaced token: {}", again["replaced"]),
    );
    let healed = launch(&mut device, &provider, LaunchOptions::default(), &mut log).await;
    log.check(
        healed.status.success() && healed.report()["request"]["status"] == 200,
        format!(
            "the launch after registering succeeds: {}",
            healed.describe()
        ),
    );
    let tokens = server.device_tokens().await;
    let active: Vec<&Value> = tokens.iter().filter(|token| token["active"] == true).collect();
    log.check(
        tokens.len() == 2 && active.len() == 1 && active[0]["token_id"] == again["token_id"],
        format!(
            "two tokens issued in all, only the new one active: {} rows",
            tokens.len()
        ),
    );
}

// ---------------------------------------------------------------------------
// Decision Q31: which agents remote mode applies to
// ---------------------------------------------------------------------------

/// The capture sessions the proxy has issued (one log directory each).
fn capture_session_count(proxy: &Proxy) -> usize {
    std::fs::read_dir(proxy.state_dir.join("capture-sessions"))
        .map(|entries| entries.flatten().filter(|entry| entry.path().is_dir()).count())
        .unwrap_or(0)
}

/// Whether `launch` ran directly with the device's own login: the agent had
/// the operator's key, no relay, and connected to the provider address
/// itself. (The probe does not trust the simulated provider's throwaway CA
/// without the proxy's trust environment, so its TLS handshake there fails
/// and the launch exits non-zero; the TCP connection is what counts.)
fn launched_directly(launch: &Launch) -> bool {
    let report = launch.report();
    report["env"]["ANTHROPIC_API_KEY"] == OPERATOR_KEY
        && report["env"].get("HTTPS_PROXY").is_none_or(Value::is_null)
        && report["request"]["route"]
            .as_str()
            .is_some_and(|route| route.starts_with("direct "))
}

/// Spec § Which agents remote mode applies to (Q31), with remote mode on for
/// the whole device (`[llm-proxy] url`):
///
/// 1. an agent in `llm-proxy.direct-agents` launches directly with its own
///    login, announced on stderr, and the proxy issues no capture session;
/// 2. with `llm-proxy.unserved-agents = "direct"`, an agent the proxy has no
///    account for (its registry set aside on the proxy host) launches
///    directly, with the line naming `remote_proxy_no_account`;
/// 3. the same agent goes through the proxy again once the proxy host serves
///    it (the vacuity guard: the setting does not bypass a servable agent);
/// 4. a refusal outside that class still fails the launch: an `--account`
///    the proxy does not have, and a revoked device token, each with no
///    provider connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents() {
    let mut log =
        TestLog::new("e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents");
    let (work, server, mut provider, proxy, mut device) = topology(&mut log).await;
    let direct = || LaunchOptions {
        // A direct launch would otherwise start the local capture proxy;
        // without it the probe reaches the simulated provider itself.
        extra_args: vec!["--no-monitoring"],
        ..LaunchOptions::default()
    };

    // ---- 1. direct-agents ----
    device.append_llm_proxy("direct-agents = [\"claude\"]\n");
    let sessions = capture_session_count(&proxy);
    let accepted = provider.accepted();
    let listed = launch(&mut device, &provider, direct(), &mut log).await;
    log.check(
        launched_directly(&listed),
        format!(
            "a listed agent launches directly with its own login: {}",
            listed.describe()
        ),
    );
    log.check(
        listed.stderr.contains(
            "ah: llm-proxy: claude is listed in llm-proxy.direct-agents; it launches directly",
        ),
        "the launch says why it is direct",
    );
    log.check(
        capture_session_count(&proxy) == sessions,
        "the proxy issued no capture session",
    );
    log.check(
        provider.accepted() == accepted + 1,
        "the agent connected to the provider itself",
    );

    // ---- 2. unserved-agents = "direct", the proxy serves no claude account ----
    device.write_config(&server, Some(&proxy.url()), None);
    device.append_llm_proxy("unserved-agents = \"direct\"\n");
    // The proxy host serves no claude account while its registry is set
    // aside (decision Q33: an unnamed session takes any active account, so
    // dropping the configured default no longer unserves the agent).
    let registry_file = work.path().join("proxy-host-credentials").join("accounts.toml");
    let set_aside = registry_file.with_extension("toml.set-aside");
    std::fs::rename(&registry_file, &set_aside).expect("unserve claude");
    let accepted = provider.accepted();
    let unserved = launch(&mut device, &provider, direct(), &mut log).await;
    log.check(
        launched_directly(&unserved),
        format!(
            "an agent the proxy serves no account of launches directly: {}",
            unserved.describe()
        ),
    );
    log.check(
        unserved.stderr.contains("serves no claude account (remote_proxy_no_account)")
            && unserved.stderr.contains("llm-proxy.unserved-agents = \"direct\""),
        "the line names the refusal and the setting",
    );
    log.check(
        provider.accepted() == accepted + 1,
        "the agent connected to the provider itself",
    );

    // ---- 3. a servable agent still goes through the proxy ----
    std::fs::rename(&set_aside, &registry_file).expect("serve claude again");
    let sessions = capture_session_count(&proxy);
    let served = launch(&mut device, &provider, direct(), &mut log).await;
    log.check(
        served.status.success()
            && served.report()["request"]["status"] == 200
            && served.report()["env"]["ANTHROPIC_AUTH_TOKEN"] == PLACEHOLDER,
        format!(
            "a servable agent goes through the proxy: {}",
            served.describe()
        ),
    );
    log.check(
        provider.seen().last().map(|seen| seen.header_values("x-api-key"))
            == Some(vec![HOST_CLAUDE_KEY.to_string()]),
        "its request carried the proxy-host key",
    );
    log.check(
        capture_session_count(&proxy) == sessions + 1,
        "one capture session, opened before the agent was prepared and joined by the launch",
    );
    log.check(
        !served.stderr.contains("ah: llm-proxy:"),
        "a routed launch prints no direct-launch line",
    );

    // ---- 4. refusals that never fall back ----
    let accepted = provider.accepted();
    let named = launch(
        &mut device,
        &provider,
        LaunchOptions {
            account: Some("no-such-account"),
            ..direct()
        },
        &mut log,
    )
    .await;
    log.check(
        !named.status.success()
            && named.stderr.contains("remote_proxy_account_not_found")
            && named.report.is_none(),
        format!(
            "an --account the proxy lacks fails before the agent starts: {}",
            named.describe()
        ),
    );
    let tokens = server.device_tokens().await;
    let id = tokens
        .first()
        .and_then(|token| token["token_id"].as_str())
        .expect("the device registered a token")
        .to_string();
    let (status, body) = server.call(reqwest::Method::DELETE, &format!("/tokens/{id}"), None).await;
    assert_eq!(status, 200, "revoke: {body}");
    std::fs::rename(&registry_file, &set_aside).expect("unserve claude");
    let revoked = launch(&mut device, &provider, direct(), &mut log).await;
    log.check(
        !revoked.status.success() && revoked.report.is_none(),
        format!(
            "a revoked token fails the launch even with unserved-agents = \"direct\": {}",
            revoked.describe()
        ),
    );
    log.check(
        revoked.stderr.contains("ah servers proxy register")
            && !revoked.stderr.contains("launches directly"),
        "the diagnostic names the token fix and no fallback happens",
    );
    log.check(
        provider.accepted() == accepted,
        "neither refused launch connected to the provider",
    );
}

// ---------------------------------------------------------------------------
// Devcontainer and VM guests (RLP-AREQ5, decisions Q63-Q66)
// ---------------------------------------------------------------------------
//
// `ah agent start --sandbox --sandbox-type devcontainer|vm` in remote mode,
// end to end with the real server, proxy and `ah`. The guest's executor is
// stood in for by a loopback endpoint at `AH_VM_SESSION_LAUNCH_URL` (the
// production test seam of `run_vm_task`) that does what the guest's executor
// daemon does with the launch's scoped credential payload: installs its files
// under the agent's home, expands `${AH_AGENT_HOME}` in its variables
// (`guest::expand_agent_home_reference`, the function the daemon calls) and
// starts the agent with them, in a **real guest**:
//
// - a Docker or Podman container on the host's network (`--network host`, the
//   devcontainer launcher's default), whose root filesystem is a locally
//   present image and whose agent binary comes from the host's Nix store
//   (mounted read-only);
// - a QEMU/KVM guest with user-mode networking, booted from the host's
//   kernel with an initramfs holding busybox, the agent and the payload.
//
// The agent is `remote-proxy-probe-agent`, as above. What is mocked, and why:
// the enrollment channel (bootstrap, QUIC `ExecuteAgent`) between the host and
// the guest's daemon, which carries the payload unchanged and is not what
// RLP-AREQ5 changes, and whose real form needs an `ah`-baked image and a
// running fleet; and the starting-point image, recorded in a test database
// (`AH_STARTING_POINT_DB_URL`) so the launch selects it instead of building a
// project image. The network path from the guest to the host's relay is the
// real one: the host's loopback in the container, `10.0.2.2` in the VM.
//
// A host without a container runtime (or a local image), or without KVM,
// QEMU, a busybox and the running kernel's e1000 module, skips the test with
// a message and a skip record; `AH_TEST_REQUIRE_DEVCONTAINER=1` and
// `AH_TEST_REQUIRE_KVM=1` turn those skips into failures.

const REQUIRE_DEVCONTAINER_ENV: &str = "AH_TEST_REQUIRE_DEVCONTAINER";
const REQUIRE_KVM_ENV: &str = "AH_TEST_REQUIRE_KVM";
/// The guest agent's home.
const GUEST_HOME: &str = "/home/agent";
const GUEST_REPORT: &str = "/home/agent/probe-report.json";
const GUEST_PROBE: &str = "/opt/ah/probe";
const CONSOLE_REPORT_BEGIN: &str = "AH-GUEST-REPORT-BEGIN";
const CONSOLE_REPORT_END: &str = "AH-GUEST-REPORT-END";
const GUEST_DEADLINE_SECS: u64 = 150;

/// Skip (or, when `require_env` is `1`, fail) a guest test whose substrate
/// this host lacks.
fn guest_unavailable(log: &mut TestLog, test: &str, require_env: &str, reason: &str) {
    log.line(format!("SKIPPED: {reason}"));
    println!("SKIPPED {test}: {reason}. Set {require_env}=1 to make this a failure.");
    if std::env::var(require_env).as_deref() == Ok("1") {
        log.check(false, format!("{require_env}=1 but {reason}"));
    }
    ci_skip_tracker::record_skipped_test(test, reason);
}

/// How the stand-in executor runs a guest.
#[derive(Clone, Debug)]
enum GuestSubstrate {
    /// A `--network host` container of `image`, running the probe, or the
    /// real agent binary `real_agent` (from the Nix store).
    Container {
        runtime: String,
        image: String,
        real_agent: Option<PathBuf>,
    },
    /// A QEMU/KVM guest with user-mode networking and an e1000 NIC.
    Qemu {
        kernel: PathBuf,
        busybox: PathBuf,
        nic_module: PathBuf,
    },
}

/// What one guest session left for the test to inspect.
#[derive(Clone, Debug, Default)]
struct GuestEvidence {
    /// The `vm-sessions/launch` request `ah` sent.
    request: Value,
    /// The guest agent's report.
    report: Value,
    /// The `HTTPS_PROXY` the guest was given.
    proxy_url: String,
    /// The files installed in the guest agent's home, by relative path.
    files: Vec<(String, String)>,
    /// Everything the guest held, by where: its environment, its files and
    /// filesystem, the container's or VM's configuration, its console.
    held: Vec<(String, Vec<u8>)>,
}

/// The stand-in for the guest's executor (see the section header).
struct StandInExecutor {
    url: String,
    evidence: Arc<std::sync::Mutex<Vec<GuestEvidence>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StandInExecutor {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StandInExecutor {
    async fn start(substrate: GuestSubstrate, work: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind executor");
        let url = format!("http://{}", listener.local_addr().expect("executor addr"));
        let evidence = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = evidence.clone();
        let work = work.to_path_buf();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let substrate = substrate.clone();
                let work = work.clone();
                let shared = shared.clone();
                tokio::spawn(async move {
                    serve_executor(stream, substrate, work, shared).await;
                });
            }
        });
        Self {
            url,
            evidence,
            task,
        }
    }

    fn sessions(&self) -> Vec<GuestEvidence> {
        self.evidence.lock().expect("evidence").clone()
    }
}

/// One HTTP exchange with `ah`: `POST /api/v1/vm-sessions/launch` runs the
/// guest and answers `agent_exited`; anything else is `404`.
async fn serve_executor(
    mut stream: TcpStream,
    substrate: GuestSubstrate,
    work: PathBuf,
    evidence: Arc<std::sync::Mutex<Vec<GuestEvidence>>>,
) {
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 8192];
    let head_end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while raw.len() < head_end + length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
        }
    }
    let respond = |status: &str, body: String| {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        )
    };
    if !head.starts_with("POST /api/v1/vm-sessions/launch ") {
        let _ = stream.write_all(respond("404 Not Found", "{}".to_string()).as_bytes()).await;
        return;
    }
    let request: Value = serde_json::from_slice(&raw[head_end..head_end + length])
        .unwrap_or_else(|error| json!({ "unparsed": error.to_string() }));
    let session = tokio::task::spawn_blocking(move || run_guest(&substrate, &work, request))
        .await
        .expect("guest task");
    let response = json!({
        "session_id": "g11-guest-session",
        "executor_id": "g11-stand-in-executor",
        "status": "agent_exited",
        "bootstrap_jti": "",
        "exit_code": session.1,
        "stdout": "",
        "stderr": session.2,
    });
    evidence.lock().expect("evidence").push(session.0);
    let _ = stream.write_all(respond("200 OK", response.to_string()).as_bytes()).await;
}

/// Install the payload as the guest's executor daemon does, run the agent in
/// the guest, and collect the evidence, the agent's exit code and a
/// diagnostic.
fn run_guest(
    substrate: &GuestSubstrate,
    work: &Path,
    request: Value,
) -> (GuestEvidence, i32, String) {
    let dir = work.join(format!("guest-{}", uuid::Uuid::new_v4().simple()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("guest home");
    let mut evidence = GuestEvidence {
        request: request.clone(),
        ..GuestEvidence::default()
    };
    for file in request["credential_files"].as_array().into_iter().flatten() {
        let relative = file["relative_path"].as_str().unwrap_or_default().to_string();
        let contents = file["contents_utf8"].as_str().unwrap_or_default().to_string();
        let path = Path::new(&relative);
        assert!(
            !relative.is_empty()
                && path.components().all(|part| matches!(part, std::path::Component::Normal(_))),
            "a credential file path stays under the agent's home: {relative}"
        );
        let target = home.join(path);
        std::fs::create_dir_all(target.parent().expect("parent")).expect("file dir");
        std::fs::write(&target, &contents).expect("install file");
        evidence.files.push((relative, contents));
    }
    let mut env: Vec<(String, String)> = request["credential_env"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["name"].as_str().unwrap_or_default().to_string(),
                ah_cli::agent::remote_llm_proxy::guest::expand_agent_home_reference(
                    entry["value"].as_str().unwrap_or_default(),
                    Path::new(GUEST_HOME),
                ),
            )
        })
        .collect();
    env.push(("HOME".to_string(), GUEST_HOME.to_string()));
    evidence.proxy_url = env
        .iter()
        .find(|(name, _)| name == "HTTPS_PROXY")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    evidence.held.push((
        "the guest agent's environment".to_string(),
        env.iter()
            .map(|(name, value)| format!("{name}={value}\n"))
            .collect::<String>()
            .into_bytes(),
    ));
    let (exit_code, diagnostic) = match substrate {
        GuestSubstrate::Container {
            runtime,
            image,
            real_agent,
        } => run_container(
            runtime,
            image,
            real_agent.as_deref(),
            &dir,
            &home,
            &env,
            &mut evidence,
        ),
        GuestSubstrate::Qemu {
            kernel,
            busybox,
            nic_module,
        } => run_qemu(
            kernel,
            busybox,
            nic_module,
            &dir,
            &home,
            &env,
            &mut evidence,
        ),
    };
    for file in files_under(&[&home]) {
        let bytes = std::fs::read(&file).unwrap_or_default();
        evidence.held.push((format!("the guest file {}", file.display()), bytes));
    }
    (evidence, exit_code, diagnostic)
}

/// The bound on each container-runtime call of [`ContainerGuard`]'s cleanup.
const CONTAINER_CLEANUP_STEP_SECS: u64 = 30;

/// Removes the container when dropped.
struct ContainerGuard {
    runtime: String,
    name: String,
}

impl Drop for ContainerGuard {
    /// `rm -f` right after a run can leave the container `Dead` (its removal
    /// raced the runtime releasing its mounts), so it is retried until the
    /// container is gone. Every runtime call is bounded by `timeout`, so a
    /// hung runtime cannot hang the test; a container still present after the
    /// last attempt is named on stderr for manual removal.
    fn drop(&mut self) {
        let runtime = |args: &[&str]| {
            Command::new("timeout")
                .arg(CONTAINER_CLEANUP_STEP_SECS.to_string())
                .arg(&self.runtime)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        for _ in 0..40 {
            runtime(&["rm", "-f", &self.name]);
            if !runtime(&["container", "inspect", &self.name]) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        eprintln!(
            "WARNING: the test container {} could not be removed; remove it with `{} rm -f {}`",
            self.name, self.runtime, self.name
        );
    }
}

/// Run the agent in a `--network host` container of `image`.
fn run_container(
    runtime: &str,
    image: &str,
    real_agent: Option<&Path>,
    dir: &Path,
    home: &Path,
    env: &[(String, String)],
    evidence: &mut GuestEvidence,
) -> (i32, String) {
    use std::os::unix::fs::MetadataExt as _;
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let owner = std::fs::metadata(home).expect("home metadata");
    let guard = ContainerGuard {
        runtime: runtime.to_string(),
        name: format!("ah-g11-guest-{}", uuid::Uuid::new_v4().simple()),
    };
    let mut create = Command::new(runtime);
    create
        .args(["create", "--name", &guard.name, "--network", "host"])
        .args(["--user", &format!("{}:{}", owner.uid(), owner.gid())])
        // The agent binary is the host's build, linked against the Nix store.
        .args(["-v", "/nix/store:/nix/store:ro"])
        .arg("-v")
        .arg(format!("{}:{GUEST_PROBE}:ro", probe.display()))
        .arg("-v")
        .arg(format!("{}:{GUEST_HOME}", home.display()))
        .args(["-w", GUEST_HOME]);
    for (name, value) in env {
        create.arg("-e").arg(format!("{name}={value}"));
    }
    match real_agent {
        // The real agent, one non-interactive turn; its updater and other
        // non-essential traffic are switched off (the relay refuses any
        // local tunnel in this test anyway).
        Some(agent) => {
            create
                .args(["-e", "DISABLE_AUTOUPDATER=1"])
                .args(["-e", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"])
                .arg(image)
                .arg(agent)
                .args(["-p", "Say hello.", "--output-format", "text"]);
        }
        None => {
            create.args([image, GUEST_PROBE, "--report", GUEST_REPORT]);
        }
    }
    let created = create.reliable_output().expect("create the container");
    if !created.status.success() {
        return (
            125,
            format!(
                "{runtime} create failed: {}",
                String::from_utf8_lossy(&created.stderr)
            ),
        );
    }
    let started = Command::new("timeout")
        .arg(GUEST_DEADLINE_SECS.to_string())
        .args([runtime, "start", "-a", &guard.name])
        .reliable_output()
        .expect("run the container");
    let config = Command::new(runtime)
        .args(["inspect", &guard.name])
        .reliable_output()
        .expect("inspect the container");
    evidence.held.push(("the container's configuration".to_string(), config.stdout));
    let rootfs = Command::new(runtime)
        .args(["export", &guard.name])
        .reliable_output()
        .expect("export the container");
    evidence.held.push(("the container's filesystem".to_string(), rootfs.stdout));
    evidence.report = std::fs::read_to_string(home.join("probe-report.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let _ = dir;
    (
        started.status.code().unwrap_or(1),
        format!(
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&started.stdout),
            String::from_utf8_lossy(&started.stderr)
        ),
    )
}

/// One `newc` cpio entry (the initramfs format,
/// <https://docs.kernel.org/driver-api/early-userspace/buffer-format.html>).
fn cpio_entry(archive: &mut Vec<u8>, ino: u32, name: &str, mode: u32, data: &[u8]) {
    let header = format!(
        "070701{ino:08X}{mode:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}",
        0,
        0,
        1,
        0,
        data.len(),
        0,
        0,
        0,
        0,
        name.len() + 1,
        0
    );
    archive.extend_from_slice(header.as_bytes());
    archive.extend_from_slice(name.as_bytes());
    archive.push(0);
    while !archive.len().is_multiple_of(4) {
        archive.push(0);
    }
    archive.extend_from_slice(data);
    while !archive.len().is_multiple_of(4) {
        archive.push(0);
    }
}

/// The shared objects `binary` loads, by absolute path (`ldd`), with its
/// program interpreter under the path the binary names (the left side of
/// ldd's interpreter line).
fn shared_objects(binary: &Path) -> Vec<PathBuf> {
    let output = Command::new("ldd").arg(binary).reliable_output().expect("ldd");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .flat_map(|line| {
            let (left, right) = match line.split_once("=>") {
                Some((left, right)) => (left.trim(), right),
                None => ("", line),
            };
            let right = right.split(" (").next().unwrap_or_default().trim();
            [left, right]
                .into_iter()
                .filter(|path| path.starts_with('/'))
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Boot a QEMU/KVM guest whose `/init` runs the agent with `env`, and read
/// its report from the console.
#[allow(clippy::too_many_arguments)]
fn run_qemu(
    kernel: &Path,
    busybox: &Path,
    nic_module: &Path,
    dir: &Path,
    home: &Path,
    env: &[(String, String)],
    evidence: &mut GuestEvidence,
) -> (i32, String) {
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let mut exports = String::new();
    for (name, value) in env {
        exports.push_str(&format!("export {name}={}\n", shell_words::quote(value)));
    }
    let init = format!(
        "#!/bin/busybox sh\nB=/bin/busybox\n$B mkdir -p /proc /sys /dev /tmp\n\
         $B mount -t proc proc /proc\n$B mount -t sysfs sysfs /sys\n\
         $B mount -t devtmpfs devtmpfs /dev\n$B insmod /nic.ko\n\
         $B ip link set lo up\n$B ip link set eth0 up\n\
         $B ip addr add 10.0.2.15/24 dev eth0\n$B ip route add default via 10.0.2.2\n\
         i=0; while [ \"$($B cat /sys/class/net/eth0/carrier 2>/dev/null)\" != 1 ] && [ $i -lt 100 ]; \
         do $B usleep 100000; i=$((i+1)); done\n$B ip addr show eth0\n$B ip route\n\
         {exports}cd {GUEST_HOME}\n{GUEST_PROBE} --report {GUEST_REPORT}\nstatus=$?\n\
         echo {CONSOLE_REPORT_BEGIN}\n$B cat {GUEST_REPORT}\necho\necho {CONSOLE_REPORT_END}\n\
         echo AH-GUEST-EXIT=$status\n$B sync\n$B poweroff -f\n"
    );
    let mut entries: Vec<(String, u32, Vec<u8>)> = vec![
        ("/init".to_string(), 0o100755, init.into_bytes()),
        (
            "/bin/busybox".to_string(),
            0o100755,
            std::fs::read(busybox).expect("read busybox"),
        ),
        (
            GUEST_PROBE.to_string(),
            0o100755,
            std::fs::read(&probe).expect("read the probe"),
        ),
        (
            "/nic.ko".to_string(),
            0o100644,
            std::fs::read(nic_module).expect("read the NIC module"),
        ),
    ];
    let mut libraries: Vec<PathBuf> = shared_objects(busybox);
    libraries.extend(shared_objects(&probe));
    libraries.sort();
    libraries.dedup();
    for library in libraries {
        entries.push((
            library.display().to_string(),
            0o100755,
            std::fs::read(&library).expect("read a shared object"),
        ));
    }
    for file in files_under(&[home]) {
        let relative = file.strip_prefix(home).expect("under home");
        entries.push((
            format!("{GUEST_HOME}/{}", relative.display()),
            0o100644,
            std::fs::read(&file).expect("read a payload file"),
        ));
    }
    let mut directories = std::collections::BTreeSet::new();
    for (path, _, _) in &entries {
        let mut parent = Path::new(path).parent();
        while let Some(dir) = parent.filter(|dir| *dir != Path::new("/")) {
            directories.insert(dir.display().to_string());
            parent = dir.parent();
        }
    }
    directories.insert(GUEST_HOME.to_string());
    let mut archive = Vec::new();
    let mut ino = 1;
    for directory in &directories {
        cpio_entry(
            &mut archive,
            ino,
            directory.trim_start_matches('/'),
            0o040755,
            &[],
        );
        ino += 1;
    }
    for (path, mode, data) in &entries {
        cpio_entry(&mut archive, ino, path.trim_start_matches('/'), *mode, data);
        ino += 1;
    }
    cpio_entry(&mut archive, ino, "TRAILER!!!", 0, &[]);
    let initrd = dir.join("initramfs.cpio");
    std::fs::write(&initrd, &archive).expect("write the initramfs");
    let args: Vec<String> = vec![
        "-enable-kvm".into(),
        "-cpu".into(),
        "host".into(),
        "-m".into(),
        "512".into(),
        "-display".into(),
        "none".into(),
        "-serial".into(),
        "stdio".into(),
        "-monitor".into(),
        "none".into(),
        "-no-reboot".into(),
        "-kernel".into(),
        kernel.display().to_string(),
        "-initrd".into(),
        initrd.display().to_string(),
        "-append".into(),
        "console=ttyS0 panic=-1 rdinit=/init loglevel=3".into(),
        "-nic".into(),
        "user,model=e1000".into(),
    ];
    evidence.held.push((
        "the VM's configuration".to_string(),
        args.join(" ").into_bytes(),
    ));
    evidence.held.push(("the guest's filesystem".to_string(), archive));
    let output = Command::new("timeout")
        .arg(GUEST_DEADLINE_SECS.to_string())
        .arg("qemu-system-x86_64")
        .args(&args)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run qemu");
    let _ = std::fs::remove_file(&initrd);
    let console = String::from_utf8_lossy(&output.stdout).replace('\r', "");
    evidence.held.push((
        "the guest's console".to_string(),
        console.clone().into_bytes(),
    ));
    evidence.report = console
        .split_once(CONSOLE_REPORT_BEGIN)
        .and_then(|(_, rest)| rest.split_once(CONSOLE_REPORT_END))
        .and_then(|(report, _)| serde_json::from_str(report.trim()).ok())
        .unwrap_or(Value::Null);
    let exit_code = console
        .lines()
        .find_map(|line| line.trim().strip_prefix("AH-GUEST-EXIT="))
        .and_then(|code| code.parse().ok())
        .unwrap_or(1);
    // The console without the report, which the evidence holds already.
    let tail: String = match console.split_once(CONSOLE_REPORT_BEGIN) {
        Some((before, after)) => format!(
            "{before}{}",
            after.split_once(CONSOLE_REPORT_END).map(|(_, rest)| rest).unwrap_or_default()
        ),
        None => console.clone(),
    };
    let tail: String = tail.chars().rev().take(4000).collect::<String>().chars().rev().collect();
    (
        exit_code,
        format!(
            "qemu {}; console tail:\n{tail}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// The container runtime and a locally present image, or why there is none.
fn container_substrate() -> Result<GuestSubstrate, String> {
    let runtime = ["docker", "podman"]
        .into_iter()
        .find(|runtime| {
            Command::new(runtime)
                .arg("info")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
        .ok_or("no reachable Docker or Podman")?;
    // Only an image already present: the test never pulls.
    let image = [
        "alpine:latest",
        "debian:12",
        "ubuntu:24.04",
        "busybox:latest",
    ]
    .into_iter()
    .find(|image| {
        Command::new(runtime)
            .args(["image", "inspect", image])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
    .ok_or(format!(
        "{runtime} has none of alpine:latest, debian:12, ubuntu:24.04, busybox:latest locally"
    ))?;
    Ok(GuestSubstrate::Container {
        runtime: runtime.to_string(),
        image: image.to_string(),
        real_agent: None,
    })
}

/// A KVM guest booted from the running kernel, or why there is none.
/// `AH_TEST_VM_KERNEL`, `AH_TEST_VM_BUSYBOX` and `AH_TEST_VM_MODULES_DIR`
/// override where the kernel, a busybox binary and the kernel's modules are
/// found.
fn qemu_substrate(work: &Path) -> Result<GuestSubstrate, String> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .map_err(|error| format!("/dev/kvm is not usable: {error}"))?;
    let on_path = |name: &str| {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
    };
    on_path("qemu-system-x86_64").ok_or("qemu-system-x86_64 is not on PATH")?;
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map_err(|error| format!("the kernel release: {error}"))?
        .trim()
        .to_string();
    let kernel = std::env::var_os("AH_TEST_VM_KERNEL")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            PathBuf::from("/run/current-system/kernel"),
            PathBuf::from(format!("/boot/vmlinuz-{release}")),
        ])
        .find(|path| std::fs::File::open(path).is_ok())
        .ok_or("no readable kernel image (set AH_TEST_VM_KERNEL)")?;
    let busybox = std::env::var_os("AH_TEST_VM_BUSYBOX")
        .map(PathBuf::from)
        .or_else(|| on_path("busybox"))
        .filter(|path| path.is_file())
        .ok_or("no busybox binary (set AH_TEST_VM_BUSYBOX)")?;
    let modules = std::env::var_os("AH_TEST_VM_MODULES_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            PathBuf::from(format!(
                "/run/current-system/kernel-modules/lib/modules/{release}"
            )),
            PathBuf::from(format!("/lib/modules/{release}")),
        ])
        .find(|dir| dir.is_dir())
        .ok_or("no module directory for the running kernel (set AH_TEST_VM_MODULES_DIR)")?;
    let nic = modules.join("kernel/drivers/net/ethernet/intel/e1000");
    let nic_module = work.join("e1000.ko");
    if nic.join("e1000.ko").is_file() {
        std::fs::copy(nic.join("e1000.ko"), &nic_module)
            .map_err(|error| format!("copy e1000.ko: {error}"))?;
    } else {
        let compressed = nic.join("e1000.ko.xz");
        let output = Command::new("xz")
            .arg("-dc")
            .arg(&compressed)
            .reliable_output()
            .map_err(|error| format!("xz cannot be run: {error}"))?;
        if !output.status.success() || output.stdout.is_empty() {
            return Err(format!("no e1000 module at {}", compressed.display()));
        }
        std::fs::write(&nic_module, output.stdout)
            .map_err(|error| format!("write e1000.ko: {error}"))?;
    }
    Ok(GuestSubstrate::Qemu {
        kernel,
        busybox,
        nic_module,
    })
}

/// Record the starting point the guest launch selects (`--starting-point`),
/// in a database of the test's own; returns its id and the database URL.
async fn record_guest_starting_point(
    work: &Path,
    provider: &str,
    reference: &str,
) -> (String, String) {
    use ah_domain_types::starting_point::{
        StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
        StartingPointExecutionEnvironmentKind,
    };
    let url = format!("sqlite:{}", work.join("starting-points.sqlite").display());
    let db = ah_local_db::Database::open(&url, &Default::default())
        .await
        .expect("starting-point database");
    let (kind, environment) = if provider == "oci" {
        (
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        )
    } else {
        (
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
        )
    };
    let run = uuid::Uuid::new_v4().simple().to_string();
    let record =
        ah_local_db::StartingPointStore::new(db.pool(), &ah_local_db::TenantContext::default())
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: "file:///g11-guest-e2e".to_string(),
                    resolved_source_commit: "0".repeat(40),
                    source_ref: Some("refs/heads/main".to_string()),
                    recipe_cache_key: format!("g11-guest-{run}"),
                    recipe_name: "g11-guest".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: format!("g11-guest-parent-{run}"),
                    artifact_kind: kind,
                    provider: provider.to_string(),
                    provider_reference: reference.to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: environment,
                        name: if provider == "oci" {
                            "devcontainer"
                        } else {
                            "local-vm"
                        }
                        .to_string(),
                    },
                    architecture: StartingPointArchitecture::current(),
                    size_bytes: 4096,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(4096),
                    build_duration: Duration::from_millis(1),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("record the starting point");
    (record.id, url)
}

/// `ah agent start --agent claude --sandbox` with `target_args` on `device`,
/// served by `executor`.
async fn guest_launch(
    device: &mut Device,
    executor: &StandInExecutor,
    db_url: &str,
    target_args: &[&str],
    extra_env: &[(&str, &str)],
    log: &mut TestLog,
) -> Launch {
    device.launches += 1;
    let run = device.launches;
    let mut command = device_ah(device);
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
            "--sandbox",
        ])
        .args(target_args)
        .arg("--cwd")
        .arg(&device.work)
        .args([
            "--session-id",
            &format!("ses-guest-e2e-{run}"),
            "--prompt",
            "Say hello.",
        ])
        .env("AH_VM_SESSION_LAUNCH_URL", &executor.url)
        .env("AH_STARTING_POINT_DB_URL", db_url)
        // The host side never runs the agent; a stand-in keeps the adapter's
        // version probe off the developer's own `claude`.
        .env(
            "AH_CLAUDE_BINARY",
            ah_test_paths::require_executable("remote-proxy-probe-agent"),
        )
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy"),
        )
        // The operator exported a key of their own; it must not reach the guest.
        .env("ANTHROPIC_API_KEY", OPERATOR_KEY)
        .env("AH_LOG_LEVEL", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, value) in extra_env {
        command.env(name, value);
    }
    let child = command.spawn().expect("spawn ah agent start");
    let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ah agent start did not finish (log {})", log.path.display()))
        .expect("wait for ah");
    let launch = Launch {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        report_path: PathBuf::new(),
        report: None,
    };
    log.line(format!(
        "guest launch {run}: {}\nstdout:\n{}\nstderr:\n{}",
        launch.status, launch.stdout, launch.stderr
    ));
    launch
}

/// RLP-AREQ5 for one guest launch: the guest's agent completed its request
/// through the guest relay and the proxy, and nothing the guest held, nor the
/// launch request, carries the device token, the capture session, a real
/// credential or the CA's key; the relay is gone once the launch returned.
fn assert_guest_served(
    log: &mut TestLog,
    run: &Launch,
    executor: &StandInExecutor,
    provider: &mut Provider,
    proxy: &Proxy,
    device: &Device,
    guest_host: &str,
) {
    log.check(
        run.status.success(),
        format!("the guest launch succeeds: {}", run.describe()),
    );
    let sessions = executor.sessions();
    log.check(
        sessions.len() == 1,
        format!(
            "the executor ran exactly one guest session: {}",
            sessions.len()
        ),
    );
    let guest = sessions[0].clone();
    log.line(format!("guest report: {}", {
        let mut shown = guest.report.clone();
        if let Some(object) = shown.as_object_mut() {
            object.remove("ancestors");
        }
        shown
    }));

    // ---- vacuity guard: the guest's agent was served through the relay ----
    log.check(
        guest.report["request"]["status"] == 200
            && guest.report["request"]["body"]
                .as_str()
                .is_some_and(|body| body.contains(PROVIDER_BODY)),
        format!(
            "the guest agent's request reached the provider: {}",
            guest.report["request"]
        ),
    );
    log.check(
        guest.proxy_url.starts_with("http://ah-guest:")
            && guest.proxy_url.contains(&format!("@{guest_host}:")),
        "the guest's HTTPS_PROXY is the guest relay at its host address, with the guest key",
    );
    let seen: Vec<Vec<String>> =
        provider.seen().iter().map(|seen| seen.header_values("x-api-key")).collect();
    log.check(
        seen == vec![vec![HOST_CLAUDE_KEY.to_string()]],
        format!("the provider received one request with the proxy-host key: {seen:?}"),
    );
    log.check(
        capture_session_count(proxy) == 1,
        "the launch opened exactly one capture session",
    );
    let session_dir = std::fs::read_dir(proxy.state_dir.join("capture-sessions"))
        .expect("capture sessions")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .expect("the capture session");
    let capture_session_id = session_dir.file_name().expect("name").to_string_lossy().into_owned();
    let served = std::fs::read_to_string(session_dir.join("requests.jsonl")).unwrap_or_default();
    log.check(
        served.lines().filter(|line| !line.trim().is_empty()).count() == 1,
        "the proxy served the guest's request under that capture session",
    );

    // ---- the guest has the placeholder and the public CA only ----
    let env = guest.report["env"].as_object().cloned().unwrap_or_default();
    log.check(
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER),
        "the guest's ANTHROPIC_AUTH_TOKEN is the placeholder",
    );
    let ca_path = env.get("NODE_EXTRA_CA_CERTS").and_then(Value::as_str).unwrap_or_default();
    let ca_relative = ca_path.strip_prefix(&format!("{GUEST_HOME}/")).unwrap_or_default();
    let ca_pem = guest
        .files
        .iter()
        .find(|(relative, _)| relative == ca_relative)
        .map(|(_, contents)| contents.clone())
        .unwrap_or_default();
    log.check(
        llm_api_proxy::remote::ca::inspect(&ca_pem).ok().map(|ca| ca.sha256)
            == Some(proxy.sha256()),
        format!("the guest's NODE_EXTRA_CA_CERTS ({ca_path}) is the verified proxy CA"),
    );

    // ---- nothing secret reached the guest, or the launch request ----
    let token = device.cached_token().expect("ah cached a device token");
    let ca_key = std::fs::read_to_string(proxy.state_dir.join("ca-key.pem")).unwrap_or_default();
    let ca_key_body: String = ca_key
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("\n");
    log.check(
        ca_key_body.len() > 40,
        "the proxy's CA key was read for the scan",
    );
    let mut scanned = guest.held.clone();
    scanned.push((
        "the vm-sessions/launch request".to_string(),
        guest.request.to_string().into_bytes(),
    ));
    scanned.push((
        "the guest agent's report (environment, argv)".to_string(),
        guest.report.to_string().into_bytes(),
    ));
    log.check(
        scanned.len() >= 6,
        format!("the scan covers {} sources", scanned.len()),
    );
    for (label, secret) in [
        ("the device token", token.as_str()),
        ("the capture session id", capture_session_id.as_str()),
        ("the proxy-host key", HOST_CLAUDE_KEY),
        ("the proxy host's other key", HOST_TEAM_KEY),
        ("the operator's exported key", OPERATOR_KEY),
        ("the proxy CA's private key", ca_key_body.as_str()),
    ] {
        for (source, bytes) in &scanned {
            let found = bytes.windows(secret.len()).any(|window| window == secret.as_bytes());
            log.check(!found, format!("{source} does not carry {label}"));
        }
    }

    // ---- the relay ended with the session ----
    let port = guest
        .proxy_url
        .rsplit(':')
        .next()
        .and_then(|port| port.trim_end_matches('/').parse::<u16>().ok())
        .expect("the relay port");
    log.check(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err(),
        format!("nothing listens at the guest relay's port {port} after the launch"),
    );
}

/// RLP-AREQ5 in a devcontainer: a `--network host` container's agent is
/// served by the guest relay on the host's loopback, and the container holds
/// no device token or real credential. Before G11 the launch was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_serves_a_devcontainer_guest_through_the_guest_relay() {
    let test = "e2e_remote_proxy_serves_a_devcontainer_guest_through_the_guest_relay";
    let mut log = TestLog::new(test);
    let substrate = match container_substrate() {
        Ok(substrate) => substrate,
        Err(reason) => return guest_unavailable(&mut log, test, REQUIRE_DEVCONTAINER_ENV, &reason),
    };
    log.line(format!("substrate: {substrate:?}"));
    let GuestSubstrate::Container { image, .. } = &substrate else {
        unreachable!("a container substrate")
    };
    let (work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let (starting_point, db_url) = record_guest_starting_point(work.path(), "oci", image).await;
    let executor = StandInExecutor::start(substrate, work.path()).await;
    let run = guest_launch(
        &mut device,
        &executor,
        &db_url,
        &[
            "--sandbox-type",
            "devcontainer",
            "--starting-point",
            &starting_point,
        ],
        &[],
        &mut log,
    )
    .await;
    assert_guest_served(
        &mut log,
        &run,
        &executor,
        &mut provider,
        &proxy,
        &device,
        "127.0.0.1",
    );
}

/// RLP-AREQ5 in a VM: a local QEMU guest's agent reaches the guest relay at
/// its user-mode gateway (`10.0.2.2`), and the VM holds no device token or
/// real credential. Before G11 the launch was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_serves_a_qemu_guest_through_the_guest_relay() {
    let test = "e2e_remote_proxy_serves_a_qemu_guest_through_the_guest_relay";
    let mut log = TestLog::new(test);
    let scratch = tempfile::tempdir().expect("scratch");
    let substrate = match qemu_substrate(scratch.path()) {
        Ok(substrate) => substrate,
        Err(reason) => return guest_unavailable(&mut log, test, REQUIRE_KVM_ENV, &reason),
    };
    log.line(format!("substrate: {substrate:?}"));
    let (work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    // The image the launch selects; the stand-in boots the host's kernel.
    let image = work.path().join("g11-guest.qcow2");
    std::fs::write(&image, b"QFI\xfb not a real image").expect("image file");
    let (starting_point, db_url) =
        record_guest_starting_point(work.path(), "qemu", &image.display().to_string()).await;
    let executor = StandInExecutor::start(substrate, work.path()).await;
    let run = guest_launch(
        &mut device,
        &executor,
        &db_url,
        &[
            "--sandbox-type",
            "vm",
            "--vm-orchestrator",
            "qemu",
            "--starting-point",
            &starting_point,
        ],
        &[],
        &mut log,
    )
    .await;
    assert_guest_served(
        &mut log,
        &run,
        &executor,
        &mut provider,
        &proxy,
        &device,
        "10.0.2.2",
    );
}

/// Decision Q63: a guest without a channel to the host's loopback (a bridged
/// devcontainer, a Tart VM, a guest another host's daemon starts) is refused
/// before anything is opened or booted, never launched with a direct provider
/// route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_refuses_a_guest_without_a_channel_to_the_relay() {
    let mut log = TestLog::new("e2e_remote_proxy_refuses_a_guest_without_a_channel_to_the_relay");
    let (work, _server, provider, proxy, mut device) = topology(&mut log).await;
    let substrate = GuestSubstrate::Container {
        runtime: "docker".to_string(),
        image: "unused".to_string(),
        real_agent: None,
    };
    let executor = StandInExecutor::start(substrate, work.path()).await;
    let db_url = format!("sqlite:{}", work.path().join("unused.sqlite").display());
    for (target, env, named) in [
        (
            &["--sandbox-type", "devcontainer"][..],
            &[("AH_DEVCONTAINER_NETWORK", "bridge")][..],
            "`bridge` network",
        ),
        (
            &["--sandbox-type", "vm", "--vm-orchestrator", "tart"][..],
            &[][..],
            "`tart` VM guest",
        ),
        // A guest another host's daemon would start: its loopback (and its
        // QEMU gateway) is that host's, where this host's relay is not.
        (
            &["--sandbox-type", "vm", "--vm-orchestrator", "qemu"][..],
            &[("AH_VM_SESSION_LAUNCH_URL", "http://192.0.2.10:9")][..],
            "daemon at http://192.0.2.10:9",
        ),
    ] {
        let run = guest_launch(&mut device, &executor, &db_url, target, env, &mut log).await;
        log.check(
            !run.status.success() && run.stderr.contains(named),
            format!(
                "the launch is refused naming the {named}: {}",
                run.describe()
            ),
        );
    }
    log.check(
        executor.sessions().is_empty(),
        "no guest session was launched",
    );
    log.check(
        capture_session_count(&proxy) == 0,
        "no capture session was opened",
    );
    log.check(provider.accepted() == 0, "the provider was never contacted");
}

const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

/// The real Claude Code binary in the Nix store (`claude` on `PATH`), which a
/// container with the store mounted can run, or why there is none.
fn real_claude_in_nix_store() -> Result<PathBuf, String> {
    let found = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("claude"))
                .find(|candidate| candidate.is_file())
        })
        .ok_or("no `claude` on PATH")?;
    let resolved = std::fs::canonicalize(&found)
        .map_err(|error| format!("resolve {}: {error}", found.display()))?;
    if !resolved.starts_with("/nix/store") {
        return Err(format!(
            "`claude` resolves to {}, outside the Nix store the container mounts",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// RLP-AREQ5 with the real Claude Code in a devcontainer: its own HTTP
/// stack honours the guest relay's proxy URL with the guest key (decision
/// Q64) and its request reaches the provider through the proxy with the
/// proxy host's key, while the container holds no device token or real
/// credential. The simulated provider's answer is not a Messages response,
/// so Claude Code's turn itself fails; what is asserted is the request. The
/// relay refuses every local tunnel (`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`),
/// so Claude Code's other traffic reaches no real network.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_serves_real_claude_code_in_a_devcontainer_guest() {
    let test = "e2e_remote_proxy_serves_real_claude_code_in_a_devcontainer_guest";
    let mut log = TestLog::new(test);
    let (runtime, image) = match container_substrate() {
        Ok(GuestSubstrate::Container { runtime, image, .. }) => (runtime, image),
        Ok(_) => unreachable!("a container substrate"),
        Err(reason) => return guest_unavailable(&mut log, test, REQUIRE_DEVCONTAINER_ENV, &reason),
    };
    let claude = match real_claude_in_nix_store() {
        Ok(claude) => claude,
        Err(reason) => return guest_unavailable(&mut log, test, REQUIRE_REAL_AGENTS_ENV, &reason),
    };
    log.line(format!(
        "runtime {runtime}, image {image}, claude {}",
        claude.display()
    ));
    let (work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let (starting_point, db_url) = record_guest_starting_point(work.path(), "oci", &image).await;
    let executor = StandInExecutor::start(
        GuestSubstrate::Container {
            runtime,
            image,
            real_agent: Some(claude),
        },
        work.path(),
    )
    .await;
    let run = guest_launch(
        &mut device,
        &executor,
        &db_url,
        &[
            "--sandbox-type",
            "devcontainer",
            "--starting-point",
            &starting_point,
        ],
        &[(
            llm_api_proxy::remote::relay::REFUSE_LOCAL_TUNNELS_TEST_ENV,
            "1",
        )],
        &mut log,
    )
    .await;
    let sessions = executor.sessions();
    log.check(
        sessions.len() == 1,
        format!("the executor ran one guest session: {}", run.describe()),
    );
    let seen: Vec<(String, Vec<String>)> = provider
        .seen()
        .iter()
        .map(|seen| {
            (
                seen.head.lines().next().unwrap_or_default().to_string(),
                seen.header_values("x-api-key"),
            )
        })
        .collect();
    log.line(format!("provider saw: {seen:?}"));
    log.check(
        seen.iter().any(|(line, _)| line.starts_with("POST /v1/messages")),
        format!("the real Claude Code's Messages request reached the provider: {seen:?}"),
    );
    log.check(
        seen.iter().all(|(_, keys)| *keys == vec![HOST_CLAUDE_KEY.to_string()]),
        "every request carried the proxy host's key, injected by the proxy",
    );
    log.check(
        capture_session_count(&proxy) == 1,
        "the launch opened exactly one capture session",
    );
    let token = device.cached_token().expect("ah cached a device token");
    let guest = &sessions[0];
    let mut scanned = guest.held.clone();
    scanned.push((
        "the vm-sessions/launch request".to_string(),
        guest.request.to_string().into_bytes(),
    ));
    for (label, secret) in [
        ("the device token", token.as_str()),
        ("the proxy-host key", HOST_CLAUDE_KEY),
        ("the operator's exported key", OPERATOR_KEY),
    ] {
        for (source, bytes) in &scanned {
            let found = bytes.windows(secret.len()).any(|window| window == secret.as_bytes());
            log.check(!found, format!("{source} does not carry {label}"));
        }
    }
}

// ---------------------------------------------------------------------------
// Decision Q96: the ACP client is served as its bridged agent
// ---------------------------------------------------------------------------

/// The prompt the ACP launches send and the `acp_echo` scenario's answer.
const ACP_PROMPT: &str = "Hello from Scenario";
const ACP_REPLY: &str = "Echo: Hello from Scenario";

/// Write a stand-in bridged agent named `name` into `dir`: it sends one
/// provider request the way the agent it stands in for would (the probe,
/// whose own output goes to stderr so the ACP stream stays clean), then
/// speaks ACP on its stdio as the repository's `mock-agent` with the
/// `acp_echo` scenario. Returns its path and its probe report's path.
fn write_stand_in_bridge(
    dir: &Path,
    name: &str,
    provider: &Provider,
) -> std::io::Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let report = dir.join(format!("{name}-report.json"));
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/basic/acp_echo.yaml")
        .canonicalize()?;
    let quote = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    let path = dir.join(name);
    ah_test_process_tree::write_executable(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo '0.0.1'; exit 0 ;; esac\n\
             {probe} --report {report} --direct-addr 127.0.0.1:{port} -- \"$@\" 1>&2\n\
             exec {mock} --disable-follower --scenario {scenario}\n",
            probe = quote(&ah_test_paths::require_executable(
                "remote-proxy-probe-agent"
            )),
            report = quote(&report),
            port = provider.addr.port(),
            mock = quote(&ah_test_paths::require_executable("mock-agent")),
            scenario = quote(&scenario),
        ),
    )?;
    Ok((path, report))
}

/// Run `ah agent start --agent acp --acp-agent-cmd <bridge>` on `device`,
/// with the operator's own Anthropic key exported (remote mode removes it).
async fn launch_acp(device: &Device, bridge: &str, log: &mut TestLog) -> Launch {
    let mut command = device_ah(device);
    command
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            bridge,
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&device.work)
        .args(["--session-id", "ses-remote-e2e-acp", "--prompt", ACP_PROMPT])
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy"),
        )
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &device.relay_out)
        .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "60000")
        .env("ANTHROPIC_API_KEY", OPERATOR_KEY)
        .env("AH_LOG_LEVEL", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn ah agent start --agent acp");
    let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("the ACP launch did not finish (log {})", log.path.display()))
        .expect("wait for ah");
    let launch = Launch {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        report_path: PathBuf::new(),
        report: None,
    };
    log.line(format!(
        "acp launch `{bridge}`: {}\nstdout:\n{}\nstderr:\n{}",
        launch.status, launch.stdout, launch.stderr
    ));
    launch
}

/// Decision Q96 (gap G10): `ah agent start --agent acp` in remote mode is
/// served as the agent its `--acp-agent-cmd` bridges to. The real `ah`, the
/// real relay, `serve-remote` and server; a stand-in `claude-code-acp` that
/// makes one provider request and then speaks ACP:
///
/// - the ACP session completes (the bridged agent answered the client);
/// - the bridged agent's request reached the provider through the loopback
///   relay carrying the proxy host's Claude key: the capture session was
///   Claude's (the proxy host has Claude accounts only, so a session opened
///   for any other agent would have been refused);
/// - the bridged agent ran under the ACP client under the relay, and held
///   only the placeholder (`ANTHROPIC_AUTH_TOKEN`) and the verified CA;
/// - neither the device token, the proxy host's key nor the operator's
///   exported key is in its environment, argv, its ancestors' `/proc`, the
///   files of the device or `ah`'s output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_serves_the_acp_client_as_its_bridged_agent() {
    let mut log = TestLog::new("e2e_remote_proxy_serves_the_acp_client_as_its_bridged_agent");
    let (_work, _server, mut provider, proxy, device) = topology(&mut log).await;
    let (bridge, report_path) = write_stand_in_bridge(
        &device.dir.path().join("acp-bridge"),
        "claude-code-acp",
        &provider,
    )
    .expect("stand-in bridge");

    let run = launch_acp(&device, &bridge.to_string_lossy(), &mut log).await;
    log.check(
        run.status.success(),
        format!("the ACP launch succeeds: {}", run.describe()),
    );
    log.check(
        run.stdout.contains(ACP_REPLY),
        "the bridged agent answered the ACP client",
    );
    let report: Value = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    log.line(format!("bridged agent report: {}", {
        let mut shown = report.clone();
        if let Some(object) = shown.as_object_mut() {
            object.remove("ancestors");
        }
        shown
    }));
    log.check(
        report["request"]["status"] == 200
            && report["request"]["body"]
                .as_str()
                .is_some_and(|body| body.contains(PROVIDER_BODY)),
        format!(
            "the bridged agent's request reached the provider: {}",
            report["request"]
        ),
    );
    log.check(
        report["request"]["route"]
            .as_str()
            .is_some_and(|route| route.starts_with("proxy http://127.0.0.1:")),
        "the bridged agent went through the loopback relay",
    );
    let seen: Vec<Vec<String>> =
        provider.seen().iter().map(|seen| seen.header_values("x-api-key")).collect();
    log.check(
        seen == vec![vec![HOST_CLAUDE_KEY.to_string()]],
        format!("the provider received exactly one request, carrying the proxy-host key: {seen:?}"),
    );
    log.check(
        capture_session_count(&proxy) == 1,
        "the launch opened exactly one capture session",
    );

    // ---- where the bridged agent ran, and what it held ----
    let ancestors = report["ancestors"].as_array().cloned().unwrap_or_default();
    let ancestor_running = |needles: &[&str]| {
        ancestors.iter().any(|ancestor| {
            let cmdline = ancestor["cmdline"].to_string();
            needles.iter().all(|needle| cmdline.contains(needle))
        })
    };
    log.check(
        ancestor_running(&["tui", "acp-client"]),
        "the bridged agent is the ACP client's child",
    );
    log.check(
        ancestor_running(&["raw-tls-mitm-launch", "--remote-proxy"]),
        "the ACP client runs under the device relay",
    );
    let env = report["env"].as_object().cloned().unwrap_or_default();
    log.check(
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) == Some(PLACEHOLDER)
            && env.get("ANTHROPIC_API_KEY").is_none(),
        "the bridged agent holds Claude's placeholder, not the operator's key",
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
    log.check(
        llm_api_proxy::remote::ca::inspect(&std::fs::read_to_string(ca_env).unwrap_or_default())
            .ok()
            .map(|ca| ca.sha256)
            == Some(proxy.sha256()),
        "the bridged agent's trust variable names the verified remote CA",
    );
    let token = device.cached_token().expect("ah cached a device token");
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
            format!("the bridged agent's argv does not carry {label}"),
        );
        if secret != OPERATOR_KEY {
            // `ah` itself was given the operator's key; its descendants
            // below the relay were not.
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
        } else {
            for ancestor in ancestors.iter().filter(|ancestor| {
                let cmdline = ancestor["cmdline"].to_string();
                cmdline.contains("acp-client") || cmdline.contains("raw-tls-mitm-launch")
            }) {
                log.check(
                    !ancestor["environ"].to_string().contains(secret),
                    format!(
                        "the relay and the ACP client ({}) do not carry {label}",
                        ancestor["pid"]
                    ),
                );
            }
        }
        let scanned = files_under(&[&device.home, &device.work, &device.relay_out]);
        for file in &scanned {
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
}

/// Decision Q96: an ACP client whose bridged command names no agent remote
/// mode serves fails before anything starts, naming the command and the
/// served bridges: an unknown command (the same stand-in under a name no
/// agent has) and Goose's ACP mode, whose remote-mode launch needs Goose's
/// own adapter. No capture session is opened and the provider is not
/// contacted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_refuses_an_acp_client_without_a_served_bridge() {
    let mut log = TestLog::new("e2e_remote_proxy_refuses_an_acp_client_without_a_served_bridge");
    let (_work, _server, provider, proxy, device) = topology(&mut log).await;
    let dir = device.dir.path().join("acp-bridge");
    let (unknown, unknown_report) =
        write_stand_in_bridge(&dir, "my-acp-wrapper", &provider).expect("stand-in");
    let (goose, goose_report) = write_stand_in_bridge(&dir, "goose", &provider).expect("goose");

    let unknown_cmd = unknown.to_string_lossy().into_owned();
    let goose_cmd = format!("{} acp", goose.display());
    for (bridge, report, names) in [
        (&unknown_cmd, &unknown_report, vec!["names no agent"]),
        (&goose_cmd, &goose_report, vec!["`goose`", "`ah goose`"]),
    ] {
        let run = launch_acp(&device, bridge, &mut log).await;
        log.check(
            !run.status.success(),
            format!(
                "the ACP launch bridged to `{bridge}` fails: {}",
                run.describe()
            ),
        );
        log.check(
            run.stderr.contains("cannot launch the ACP client")
                && run.stderr.contains(bridge.as_str())
                && run.stderr.contains("claude-code-acp")
                && run.stderr.contains("llm-proxy.direct-agents")
                && names.iter().all(|name| run.stderr.contains(name)),
            format!("the refusal names `{bridge}`, why and the served bridges"),
        );
        log.check(!report.exists(), "the bridged agent never started");
    }
    log.check(
        capture_session_count(&proxy) == 0,
        "no capture session was opened",
    );
    log.check(provider.accepted() == 0, "the provider was never contacted");
}

// ---------------------------------------------------------------------------
// The usage feed in remote mode (`specs/LLM-Request-Capture.md` LRC-AREQ1;
// milestone M2 of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`)
// ---------------------------------------------------------------------------
//
// The remote proxy holds the session's plaintext, emits one usage record per
// request to the hub (`POST /api/v1/llm-proxy/usage`, its service token
// scoped `llm-usage:write`), and the hub forwards it on the session's event
// stream, where the recorder (the real `ah claude`, in-process recorder)
// reads it and passes it through its live usage feed to the live view, the
// recording and the daemon (one fan-out, `RecorderEventSinks`). The launch
// runs interactively with its live viewer, in a pseudo-terminal the test
// owns ([`LiveView`]): the test reads what the live view's usage ledger
// counted from the line the recorder logs where the ledger changes, and the
// recording separately.
//
// Only the provider is replayed (`Provider::start_with`): every turn is
// answered with the repository's Anthropic Messages stream fixture
// (`crates/ah-active-proxy/tests/fixtures/anthropic_messages_tools.sse`, the
// documented wire shape: no live provider capture is checked into the
// repository), with that turn's own message id, request id, usage counts and
// usage-window header. Justification: no metered or credentialed provider
// calls, and every count asserted is known in advance. The stand-in agent
// (`remote-proxy-probe-agent --script`) sends the session's requests as
// Claude Code does (the sub-agent's `x-claude-code-agent-id`, the compaction
// prompt) and writes the transcript entries Claude Code writes, so the
// recorder's transcript fallback has a real transcript to read.

/// The recorded Anthropic stream every turn is answered with.
const ANTHROPIC_STREAM: &str =
    include_str!("../../ah-active-proxy/tests/fixtures/anthropic_messages_tools.sse");
/// The fixture's own message id, replaced per turn.
const FIXTURE_MESSAGE_ID: &str = "msg_01XyZ8kQ4mNpR7vT2wB5cD9f";

/// The two-turn session: turn, role the proxy must classify it as, input
/// tokens and output tokens of its answer.
const USAGE_TURNS: &[(&str, &str, u64, u64)] = &[
    ("main-1", "main", 101, 201),
    ("sub-1", "subagent", 102, 202),
    ("compact-1", "compaction", 103, 203),
    ("main-2", "main", 104, 204),
];

fn turn_request_id(turn: &str) -> String {
    format!("req_e2e_{turn}")
}

/// Each turn's answer for `turns`: the fixture stream with the turn's message
/// id and usage, and Anthropic's `request-id` and a usage-window header.
fn replay_for(turns: &[(&str, &str, u64, u64)]) -> ReplayAnswers {
    let answers = turns
        .iter()
        .enumerate()
        .map(|(index, (turn, _, input, output))| {
            let body = ANTHROPIC_STREAM
                .replace(FIXTURE_MESSAGE_ID, &format!("msg_e2e_{turn}"))
                .replace("\"input_tokens\":3,", &format!("\"input_tokens\":{input},"))
                .replace(
                    "\"output_tokens\":287",
                    &format!("\"output_tokens\":{output}"),
                );
            let headers = vec![
                ("request-id".to_string(), turn_request_id(turn)),
                (
                    "anthropic-ratelimit-unified-5h-utilization".to_string(),
                    format!("0.{index}"),
                ),
            ];
            (turn.to_string(), (headers, body))
        })
        .collect();
    Arc::new(answers)
}

/// The Claude Code title request the side-call catalogue recognises (LRC-AREQ1,
/// "The side-call catalogue"): the body and client headers of the capture of
/// Claude Code 2.1.322 (`crates/ah-llm-cost/tests/fixtures/side-calls/`), sent
/// without any request-class header.
const CAPTURED_TITLE: &str =
    include_str!("../../ah-llm-cost/tests/fixtures/side-calls/claude-code/2.1.322/title.json");

/// The probe's script for `turns`: each turn's request as Claude Code sends it,
/// and the transcript entries Claude Code writes for it (none for the
/// compaction call: the transcript omits it, which is why figures from it are
/// partial). An `auxiliary` turn sends the captured title request, and Claude
/// Code writes no transcript entry for it.
fn usage_script_for(turns: &[(&str, &str, u64, u64)], path: &Path) {
    let tools = json!([{"name": "Bash", "description": "run", "input_schema": {"type": "object"}}]);
    let requests: Vec<Value> = turns
        .iter()
        .map(|(turn, role, input, output)| {
            if *role == "auxiliary" {
                let captured: Value = serde_json::from_str(CAPTURED_TITLE).expect("captured title");
                let mut headers = json!({"x-e2e-turn": turn, "anthropic-version": "2023-06-01"});
                for (name, value) in captured["headers"].as_object().expect("headers") {
                    if name == "user-agent" || name == "x-app" {
                        headers[name.as_str()] = value.clone();
                    }
                }
                return json!({"headers": headers, "body": captured["body"], "transcript": []});
            }
            let mut headers = json!({"x-e2e-turn": turn, "anthropic-version": "2023-06-01"});
            let last_user = match *role {
                "compaction" => format!(
                    "{}, paying close attention to the user's explicit requests.",
                    ah_llm_usage::CLAUDE_SUMMARY_PROMPT
                ),
                _ => format!("TURN {turn}"),
            };
            if *role == "subagent" {
                headers["x-claude-code-agent-id"] = json!("agent-e2e-1");
            }
            let usage = json!({"input_tokens": input, "cache_creation_input_tokens": 1847,
                "cache_read_input_tokens": 21054, "output_tokens": output});
            let entry = |block: Value| {
                json!({"type": "assistant", "requestId": turn_request_id(turn),
                    "isSidechain": *role == "subagent",
                    "message": {"id": format!("msg_e2e_{turn}"), "model": "claude-sonnet-4-5-20250929",
                        "role": "assistant", "content": [block], "usage": usage}})
            };
            let transcript = match *role {
                // Claude Code writes one entry per content block, each with
                // the request's usage.
                "main" => vec![
                    entry(json!({"type": "thinking", "thinking": "..."})),
                    entry(json!({"type": "text", "text": "done"})),
                ],
                "subagent" => vec![entry(json!({"type": "text", "text": "found it"}))],
                _ => Vec::new(),
            };
            json!({
                "headers": headers,
                "body": {"model": "claude-sonnet-4-5-20250929", "max_tokens": 1024, "stream": true,
                    "tools": tools, "messages": [{"role": "user", "content": last_user}]},
                "transcript": transcript,
            })
        })
        .collect();
    std::fs::write(path, json!({"requests": requests}).to_string()).expect("probe script");
}

/// The usage records the recorder passed on, in the order it wrote them.
fn ledger_of(records: &[ah_rest_api_contract::SessionLlmUsageEvent]) -> ah_llm_usage::UsageLedger {
    use ah_llm_usage::LedgerExt as _;
    let mut ledger = ah_llm_usage::UsageLedger::new();
    for record in records {
        ledger.ingest_event(record);
    }
    ledger
}

fn recorded_usage(recording: &Path) -> Vec<ah_rest_api_contract::SessionLlmUsageEvent> {
    use ah_recorder::{AhrEvent, AhrReader};
    use ah_rest_api_contract::types::SessionEvent;
    let mut reader = AhrReader::new(recording).expect("open the recording");
    reader
        .read_all_events()
        .expect("read the recording")
        .iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(payload).ok()
            }
            _ => None,
        })
        .filter_map(|event| match event {
            SessionEvent::LlmUsage(record) => Some(record),
            _ => None,
        })
        .collect()
}

fn describe_usage(records: &[ah_rest_api_contract::SessionLlmUsageEvent]) -> Vec<String> {
    records
        .iter()
        .map(|record| {
            format!(
                "{} {} {}",
                record.request_id_str(),
                String::from_utf8_lossy(&record.role),
                String::from_utf8_lossy(&record.source)
            )
        })
        .collect()
}

/// What one recorded usage session delivered.
struct UsageSession {
    log: TestLog,
    server: Server,
    /// The usage records in the recording, in the order written.
    recorded: Vec<ah_rest_api_contract::SessionLlmUsageEvent>,
    /// What the live view counted, in order.
    live: Vec<LiveCounted>,
    /// How many requests the provider served.
    served: usize,
    /// The AH session the capture session was opened for.
    session_id: String,
    /// Every event of the recording, read before its directory goes.
    recording_events: Vec<ah_recorder::AhrEvent>,
    /// What the post-record viewer reads from the recording
    /// (`ah_tui::record::recorded_usage_event_feed`), read while it exists.
    post_record_feed: Vec<ah_core::SessionEvent>,
    /// The live view's screen after each step of the launch's script
    /// ([`LiveView::script`]): its label and the screen's text.
    screens: Vec<(String, String)>,
}

/// `request_id role source` of each line the live view logged.
fn describe_live(lines: &[LiveCounted]) -> Vec<String> {
    lines
        .iter()
        .map(|line| format!("{} {} {}", line.request_id, line.role, line.source))
        .collect()
}

/// How [`usage_session`] records the session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UsageRecorder {
    /// The direct launcher's recorder, with its live viewer.
    LiveView {
        /// How many requests the live view must count before the stand-in
        /// agent is let go.
        expect_counted: usize,
    },
    /// The headless passthrough recorder the REST executor runs (no live
    /// view).
    HeadlessPassthrough,
}

/// The recorded session against a topology whose proxy service token has
/// `scopes`: the provider replays [`replay_for`], the probe plays
/// [`usage_script_for`] with monitoring on, recorded as `recorder` says (with
/// the live viewer, the probe stays running until the live view counted the
/// requests it expects).
async fn usage_session(test: &str, scopes: &[&str], recorder: UsageRecorder) -> UsageSession {
    usage_session_for(test, scopes, recorder, USAGE_TURNS).await
}

/// [`usage_session`] for the session `turns` (turn, role, input tokens, output
/// tokens) describe.
async fn usage_session_for(
    test: &str,
    scopes: &[&str],
    recorder: UsageRecorder,
    turns: &[(&str, &str, u64, u64)],
) -> UsageSession {
    usage_session_with(test, scopes, recorder, turns, LiveExtras::default()).await
}

/// One account's seeded 5-hour observations: (`<agent>:<name>`, device,
/// [(used percent, minutes before the launch)]).
type FleetBurn = (&'static str, &'static str, Vec<(f64, i64)>);

/// What a usage session's test adds to the launch of a live view.
#[derive(Default)]
struct LiveExtras {
    /// The 5-hour observations the fleet made of an account before the
    /// launch, which the hub's runway is computed from: (`<agent>:<name>`,
    /// device, [(used percent, minutes before the launch)]).
    fleet_burn: Vec<FleetBurn>,
    /// The script typed into the live view ([`LiveView::script`]).
    script: Vec<LiveStep>,
    /// The device user's status-row template (`[tui.status-bar] template`,
    /// `specs/Session-Viewer-Status-Bar.md` § Configuration), when the
    /// script reads a widget the default templates leave out.
    status_template: Option<&'static str>,
}

/// [`usage_session_for`] with `extras`: the fleet's observations seeded into
/// the hub before the launch, and a script typed into the live view.
async fn usage_session_with(
    test: &str,
    scopes: &[&str],
    recorder: UsageRecorder,
    turns: &[(&str, &str, u64, u64)],
    extras: LiveExtras,
) -> UsageSession {
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    let server = Server::start_with_scopes(scopes).await;
    for (account_id, device, points) in &extras.fleet_burn {
        seed_fleet_burn(
            &server,
            device,
            account_id,
            chrono::Utc::now().timestamp_millis(),
            points,
        )
        .await;
    }
    let screens: Arc<std::sync::Mutex<Vec<(String, String)>>> = Arc::default();
    let mut provider = Provider::start_with(work.path(), Some(replay_for(turns))).await;
    let proxy = Proxy::start(&server, &provider, work.path(), &mut log).await;
    let mut device = Device::new(&server);
    device.write_config(&server, Some(&proxy.url()), None);
    if let Some(template) = extras.status_template {
        device.write_status_template(template);
    }
    let script = device.dir.path().join("usage-script.json");
    usage_script_for(turns, &script);
    let recording = device.dir.path().join("session.ahr");
    let live_log = device.dir.path().join("recorder.log");
    let release = device.dir.path().join("usage-release");
    let options = match recorder {
        UsageRecorder::LiveView { expect_counted } => LaunchOptions {
            recording: Some(recording.clone()),
            monitoring: true,
            probe_script: Some(script),
            live_view: Some(LiveView {
                log_file: live_log.clone(),
                release,
                expect_counted,
                script: extras.script,
                screens: Arc::clone(&screens),
            }),
            ..LaunchOptions::default()
        },
        UsageRecorder::HeadlessPassthrough => LaunchOptions {
            passthrough_recording: Some(recording.clone()),
            probe_script: Some(script),
            ..LaunchOptions::default()
        },
    };
    let run = launch(&mut device, &provider, options, &mut log).await;
    log.check(
        run.status.success(),
        format!(
            "the recorded launch's agent played its session: {}",
            run.describe()
        ),
    );
    let served = provider.seen().len();
    let records = recorded_usage(&recording);
    let recording_events = ah_recorder::AhrReader::new(&recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_default();
    // The post-record viewer's own reading of the recording
    // (`ah_tui::record::recorded_usage_event_feed`), while the file exists.
    let post_record_feed: Vec<ah_core::SessionEvent> =
        ah_tui::record::recorded_usage_event_feed(&recording)
            .map(|feed| feed.try_iter().collect())
            .unwrap_or_default();
    log.line(format!(
        "the post-record viewer's feed: {} usage events",
        post_record_feed.len()
    ));
    log.line(format!(
        "recorded usage records: {:?}",
        describe_usage(&records)
    ));
    let live = live_counted(&live_log);
    log.line(format!("the live view counted: {live:?}"));
    // The recorder's own account of its usage feed, for a failure's reader:
    // its log and the device's standard log.
    for path in files_under(&[device.dir.path()])
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "log"))
    {
        for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
            if line.contains("usage") || line.contains("hub") {
                log.line(format!("{}: {line}", path.display()));
            }
        }
    }
    // The AH session the capture session was opened for (what the hub keys
    // the records by).
    let ah_session_id = std::fs::read_dir(proxy.state_dir.join("capture-sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|entry| {
            let text = std::fs::read_to_string(entry.path().join("session.json")).ok()?;
            serde_json::from_str::<Value>(&text).ok()?["ah_session_id"]
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default();
    log.line(format!("capture session for AH session {ah_session_id:?}"));
    for path in &proxy.output_paths {
        log.line(format!(
            "{}:\n{}",
            path.display(),
            std::fs::read_to_string(path).unwrap_or_default()
        ));
    }
    drop(proxy);
    let screens_seen = screens.lock().expect("screens").clone();
    UsageSession {
        log,
        server,
        recorded: records,
        live,
        served,
        session_id: ah_session_id,
        recording_events,
        post_record_feed,
        screens: screens_seen,
    }
}

/// LRC-AREQ1 in remote mode: a two-turn session with one sub-agent call and
/// one compaction delivers exactly its four usage records, each once, with
/// the request ids and roles of its requests, from the remote proxy through
/// the hub to the live view (and the recording).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_usage_records_reach_the_live_view_through_the_hub_once_each() {
    let UsageSession {
        mut log,
        server,
        recorded,
        live,
        served,
        session_id,
        ..
    } = usage_session(
        "e2e_remote_proxy_usage_records_reach_the_live_view_through_the_hub_once_each",
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        UsageRecorder::LiveView {
            expect_counted: USAGE_TURNS.len(),
        },
    )
    .await;
    log.check(
        served == USAGE_TURNS.len(),
        format!("the provider served the {served} requests"),
    );
    let expected: Vec<String> = USAGE_TURNS
        .iter()
        .map(|(turn, role, _, _)| format!("{} {role} remote-proxy", turn_request_id(turn)))
        .collect();
    // The live view: what its usage ledger counted, as it counted it.
    log.check(
        describe_live(&live) == expected,
        format!(
            "the live view counted exactly the four records, each once, in order: {:?}",
            describe_live(&live)
        ),
    );
    log.check(
        live.last()
            .is_some_and(|line| line.counted == USAGE_TURNS.len() && !line.partial),
        format!(
            "the live figures count the four requests, from the proxy (not partial): {:?}",
            live.last()
        ),
    );
    // The recording: the same records, each once, with the provider's usage.
    log.check(
        describe_usage(&recorded) == expected,
        format!(
            "the recording has exactly the four records, each once, in order: {:?}",
            describe_usage(&recorded)
        ),
    );
    for ((turn, _, input, output), record) in USAGE_TURNS.iter().zip(&recorded) {
        let usage = record.usage.as_deref();
        log.check(
            usage.and_then(|usage| usage.input_tokens) == Some(*input)
                && usage.and_then(|usage| usage.output_tokens) == Some(*output)
                && usage.and_then(|usage| usage.cache_read_input_tokens) == Some(21054)
                && !record.estimated,
            format!("{turn}: the provider's usage, exact: {usage:?}"),
        );
        log.check(
            record.account.as_deref() == Some(HOST_CLAUDE_ACCOUNT.as_bytes())
                && record.window_headers.as_deref().is_some_and(|json| {
                    String::from_utf8_lossy(json)
                        .contains("anthropic-ratelimit-unified-5h-utilization")
                })
                && record.model == b"claude-sonnet-4-5-20250929",
            format!("{turn}: the serving account, the window header and the model"),
        );
    }
    let ledger = ledger_of(&recorded);
    log.check(
        ledger.len() == USAGE_TURNS.len() && !ledger.figures_partial(),
        "the recording's records count the four requests, from the proxy (not partial)",
    );
    // The hub holds them for the session (its backlog): the forwarding
    // itself, observed at the hub.
    let forwarded = hub_forwarded(&server, &session_id, &mut log).await;
    log.check(
        forwarded == USAGE_TURNS.iter().map(|(turn, ..)| turn_request_id(turn)).collect::<Vec<_>>(),
        format!("the hub forwarded the four records on the session's stream: {forwarded:?}"),
    );
}

/// The negative control: with the hub not forwarding (the proxy's service
/// token lacks `llm-usage:write`, so the hub refuses its records), the live
/// view falls back to the transcript: the main and sub-agent requests
/// counted once each from Claude Code's entries, the compaction missing, and
/// the figures marked partial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_usage_falls_back_to_the_transcript_without_hub_forwarding() {
    let transcript_turns: Vec<&(&str, &str, u64, u64)> =
        USAGE_TURNS.iter().filter(|(_, role, _, _)| *role != "compaction").collect();
    let UsageSession {
        mut log,
        recorded,
        live,
        served,
        ..
    } = usage_session(
        "e2e_remote_proxy_usage_falls_back_to_the_transcript_without_hub_forwarding",
        &[],
        UsageRecorder::LiveView {
            expect_counted: transcript_turns.len(),
        },
    )
    .await;
    log.check(
        served == USAGE_TURNS.len(),
        format!("the provider served the {served} requests"),
    );
    let expected: Vec<String> = transcript_turns
        .iter()
        .map(|(turn, role, _, _)| format!("{} {role} transcript", turn_request_id(turn)))
        .collect();
    log.check(
        describe_live(&live) == expected,
        format!(
            "the live view counted the transcript's records, each request once, the compaction \
             missing: {:?}",
            describe_live(&live)
        ),
    );
    log.check(
        live.last()
            .is_some_and(|line| line.counted == transcript_turns.len() && line.partial),
        format!("the live figures are marked partial: {:?}", live.last()),
    );
    log.check(
        describe_usage(&recorded) == expected,
        format!(
            "the recording has the same records: {:?}",
            describe_usage(&recorded)
        ),
    );
    log.check(
        ledger_of(&recorded).figures_partial(),
        "the recording's figures are marked partial",
    );
}

/// LRC-AREQ1 in the headless passthrough recorder the REST executor runs
/// (`ah agent record --passthrough --headless`): it resolves the hub's feed
/// from the configuration its recorded `ah agent start` reads, and writes the
/// session's four remote-proxy records, each once, to the recording (it has
/// no live view; the session's event sink gets what the recording gets,
/// `run_passthrough_usage_feed`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_usage_records_reach_the_headless_passthrough_recording() {
    let UsageSession {
        mut log,
        server,
        recorded,
        served,
        session_id,
        ..
    } = usage_session(
        "e2e_remote_proxy_usage_records_reach_the_headless_passthrough_recording",
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        UsageRecorder::HeadlessPassthrough,
    )
    .await;
    log.check(
        served == USAGE_TURNS.len(),
        format!("the provider served the {served} requests"),
    );
    let expected: Vec<String> = USAGE_TURNS
        .iter()
        .map(|(turn, role, _, _)| format!("{} {role} remote-proxy", turn_request_id(turn)))
        .collect();
    let forwarded = hub_forwarded(&server, &session_id, &mut log).await;
    log.check(
        forwarded == USAGE_TURNS.iter().map(|(turn, ..)| turn_request_id(turn)).collect::<Vec<_>>(),
        format!("the hub forwarded the four records on the session's stream: {forwarded:?}"),
    );
    log.check(
        describe_usage(&recorded) == expected,
        format!(
            "the passthrough recording has exactly the four records, each once, in order: {:?}",
            describe_usage(&recorded)
        ),
    );
}

/// The `N% ctx` the last main request of `recorded` makes on its 200K-window
/// model (`claude-sonnet-4-5`), computed here from the record's usage fields
/// alone (LRC-AREQ3: input + cache read + cache write + output over the
/// window, whole percent rounded), independently of the viewers' code.
fn expected_ctx(recorded: &[ah_rest_api_contract::SessionLlmUsageEvent]) -> u8 {
    let last_main = recorded
        .iter()
        .filter(|record| record.role == b"main")
        .max_by_key(|record| record.completed_at_ms)
        .expect("a main request");
    let usage = last_main.usage.as_deref().expect("its usage");
    let tokens = usage.input_tokens.unwrap_or(0)
        + usage.cache_read_input_tokens.unwrap_or(0)
        + usage.cache_creation_input_tokens.unwrap_or(0)
        + usage.output_tokens.unwrap_or(0);
    ((tokens * 100 + 100_000) / 200_000) as u8
}

/// SVSB-AREQ3 ("shown whenever a usage source is attached") for the views
/// that read a session's usage records from somewhere other than the live
/// recorder's feed, against the real M2 recording and the real hub:
///
/// - the post-record viewer and the `.ahr` replay viewer (`ah agent replay
///   --viewer`, which the dashboard opens for a finished session) read the
///   recording's records;
/// - `ah session view` folds the session's event stream
///   (`ah_cli::session_cmd::feed_session_view_events`, here the hub's) into
///   its Agent Activity model.
///
/// Each shows the last main request's `N% ctx`, not the subagent's or the
/// compaction's that complete before it. Without the bridging of `llm_usage`
/// into the core session events, neither the recording nor the stream
/// reaches a usage ledger and no view shows a figure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_usage_reaches_the_post_record_replay_and_session_views() {
    let UsageSession {
        mut log,
        server,
        recorded,
        session_id,
        recording_events,
        post_record_feed,
        ..
    } = usage_session(
        "e2e_remote_proxy_usage_reaches_the_post_record_replay_and_session_views",
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        UsageRecorder::LiveView {
            expect_counted: USAGE_TURNS.len(),
        },
    )
    .await;
    log.check(
        recorded.len() == USAGE_TURNS.len(),
        format!(
            "precondition: the recording holds the four records: {}",
            recorded.len()
        ),
    );
    let expected = expected_ctx(&recorded);
    log.line(format!("expected N% ctx: {expected}"));

    // The post-record viewer: the recording's records through the path every
    // view's events take.
    let mut post_record = ah_tui::view_model::agent_session_model::AgentSessionViewModel::new(
        "post-record",
        Vec::new(),
        20,
        ah_tui::settings::Settings::default(),
        None,
        ah_tui::theme::Theme::default(),
    );
    let feed = post_record_feed;
    for event in &feed {
        post_record.handle_session_event(event);
    }
    log.check(
        feed.len() == USAGE_TURNS.len() && post_record.context_percent_opt() == Some(expected),
        format!(
            "the post-record viewer reads the recording's {} records to {expected}% ctx: {:?}",
            feed.len(),
            post_record.context_percent_opt()
        ),
    );
    // The `.ahr` replay viewer.
    let replay = ah_tui::replay::recording_context_percent(&recording_events);
    log.check(
        replay == Some(expected),
        format!("the replay viewer shows {expected}% ctx: {replay:?}"),
    );

    // `ah session view`: the session's event stream, from the hub.
    let client = ah_rest_client::RestClient::from_url(
        &server.url(),
        ah_rest_client::AuthConfig::with_api_key(server.owner_key.clone()),
    )
    .expect("hub client");
    let (tx, rx) = crossbeam_channel::unbounded::<ah_core::SessionEvent>();
    let feeder = tokio::spawn(ah_cli::session_cmd::feed_session_view_events(
        client,
        session_id.clone(),
        tx,
    ));
    let mut viewed = ah_tui::view_model::agent_session_model::AgentSessionViewModel::new(
        "session-view",
        Vec::new(),
        20,
        ah_tui::settings::Settings::default(),
        None,
        ah_tui::theme::Theme::default(),
    );
    let mut usage_events = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while usage_events < USAGE_TURNS.len() && std::time::Instant::now() < deadline {
        let rx = rx.clone();
        let next = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(2)))
            .await
            .expect("join");
        match next {
            Ok(event) => {
                if matches!(event, ah_core::SessionEvent::LlmUsage { .. }) {
                    usage_events += 1;
                }
                viewed.handle_session_event(&event);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    feeder.abort();
    log.check(
        usage_events == USAGE_TURNS.len() && viewed.context_percent_opt() == Some(expected),
        format!(
            "`ah session view`'s event stream brings the {usage_events} records to {expected}% \
             ctx: {:?}",
            viewed.context_percent_opt()
        ),
    );
}

/// The session of [`e2e_remote_proxy_unlabelled_side_call_is_auxiliary`]: a
/// main turn, an unlabelled title call (the captured Claude Code title, which
/// carries no request-class header), and a main turn after it. The title's
/// input is high on purpose: a title counted as `main` would move the figure,
/// so the test can tell the two roles apart (the title's real usage is small).
const SIDE_CALL_TURNS: &[(&str, &str, u64, u64)] = &[
    ("main-1", "main", 101, 201),
    ("title-1", "auxiliary", 150_000, 202),
    ("main-2", "main", 60_000, 204),
];

/// LRC-AREQ1 and the side-call catalogue (`specs/LLM-Request-Capture.md`, "The
/// side-call catalogue") through the real remote proxy and the hub: an
/// unlabelled Claude Code title call is an `auxiliary` record, it reaches the
/// live view and the recording, and it does not move the status row's
/// `N% ctx`, which the last main request sets (the main turns around it do).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_unlabelled_side_call_is_auxiliary() {
    let UsageSession {
        mut log,
        server,
        recorded,
        live,
        served,
        session_id,
        ..
    } = usage_session_for(
        "e2e_remote_proxy_unlabelled_side_call_is_auxiliary",
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        UsageRecorder::LiveView {
            expect_counted: SIDE_CALL_TURNS.len(),
        },
        SIDE_CALL_TURNS,
    )
    .await;
    log.check(
        served == SIDE_CALL_TURNS.len(),
        format!("the provider served the {served} requests"),
    );
    let expected: Vec<String> = SIDE_CALL_TURNS
        .iter()
        .map(|(turn, role, _, _)| format!("{} {role} remote-proxy", turn_request_id(turn)))
        .collect();
    log.check(
        describe_usage(&recorded) == expected,
        format!(
            "the recording's roles: the title is auxiliary, the turns around it main: {:?}",
            describe_usage(&recorded)
        ),
    );
    log.check(
        describe_live(&live) == expected,
        format!(
            "the live view counted the same three records, each once, in order: {:?}",
            describe_live(&live)
        ),
    );
    // The status row's figure: the last main request's `N% ctx`. After the
    // first main turn it is that turn's; the title does not move it; the
    // second main turn does.
    let after_main_1 = expected_ctx(&recorded[..1]);
    let after_title = expected_ctx(&recorded[..2]);
    let after_main_2 = expected_ctx(&recorded);
    log.check(
        after_title == after_main_1,
        format!("the title does not move N% ctx: {after_main_1}% then {after_title}%"),
    );
    log.check(
        after_main_2 != after_main_1,
        format!("the second main turn does: {after_main_1}% then {after_main_2}%"),
    );
    let forwarded = hub_forwarded(&server, &session_id, &mut log).await;
    log.check(
        forwarded
            == SIDE_CALL_TURNS
                .iter()
                .map(|(turn, ..)| turn_request_id(turn))
                .collect::<Vec<_>>(),
        format!("the hub forwarded the three records on the session's stream: {forwarded:?}"),
    );
}

/// The usage records the hub's event stream of `session_id` carries for its
/// owner, by request id (what the hub forwards, read at the hub).
async fn hub_forwarded(server: &Server, session_id: &str, log: &mut TestLog) -> Vec<String> {
    use futures::StreamExt as _;
    let client = ah_rest_client::RestClient::from_url(
        &server.url(),
        ah_rest_client::AuthConfig::with_api_key(server.owner_key.clone()),
    )
    .expect("hub client");
    let mut forwarded = Vec::new();
    let mut stream = match client.stream_session_events(session_id).await {
        Ok(stream) => stream,
        Err(error) => {
            log.line(format!("hub stream of {session_id:?} refused: {error}"));
            return forwarded;
        }
    };
    while forwarded.len() < USAGE_TURNS.len() {
        match timeout(Duration::from_secs(10), stream.next()).await {
            Ok(Some(Ok(ah_rest_api_contract::SessionEvent::LlmUsage(record)))) => {
                forwarded.push(record.request_id_str().into_owned())
            }
            Ok(Some(Ok(other))) => log.line(format!("hub stream event: {other:?}")),
            other => {
                log.line(format!("hub stream ended: {other:?}"));
                break;
            }
        }
    }
    log.line(format!("hub forwarded: {forwarded:?}"));
    forwarded
}

// ---------------------------------------------------------------------------
// The context breakdown through the hub (LRC-AREQ4, milestone M4)
// ---------------------------------------------------------------------------

/// Claude Code's own request of its fourth turn (`claude-code` 2.1.312 against
/// a replay provider; the fixture of `ah-llm-cost`'s extractor tests), whose
/// conversation holds the tool calls the breakdown's files come from.
fn claude_code_request() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../ah-llm-cost/tests/fixtures/context-requests/claude-code-2.1.312-sdk-tools-turn4.json",
    );
    serde_json::from_str(&std::fs::read_to_string(&path).expect("the captured request"))
        .expect("the captured request is JSON")
}

/// The two main requests of the session: the conversation after its first
/// tool turn, and after all of them.
const BREAKDOWN_TURNS: &[(&str, &str, u64, u64)] =
    &[("main-1", "main", 101, 201), ("main-2", "main", 104, 204)];

/// A needle only the request's text holds (a line of a file Claude Code read):
/// the answer, the hub and the device must never carry it.
const REQUEST_TEXT_NEEDLE: &str = "alpha_28";

/// The probe's script: the two requests as Claude Code sends them (its
/// `User-Agent`, its beta set with the 1M window), with the conversation of the
/// captured request.
fn breakdown_script(path: &Path) {
    let full = claude_code_request();
    let requests: Vec<Value> = BREAKDOWN_TURNS
        .iter()
        .enumerate()
        .map(|(index, (turn, _, _, _))| {
            let mut body = full.clone();
            if index == 0 {
                // After the first tool turn: the prompt, the three calls and
                // their results.
                let messages = body["messages"].as_array().expect("messages")[..3].to_vec();
                body["messages"] = Value::Array(messages);
            }
            json!({
                "headers": {
                    "x-e2e-turn": turn,
                    "anthropic-version": "2023-06-01",
                    "user-agent": "claude-cli/2.1.312 (external, sdk-cli)",
                    "anthropic-beta": "claude-code-20250219,interleaved-thinking-2025-05-14,context-1m-2025-08-07",
                },
                "body": body,
                "transcript": [],
            })
        })
        .collect();
    std::fs::write(path, json!({"requests": requests}).to_string()).expect("probe script");
}

/// The Read calls of the replayed conversation, as the agent made them: the
/// expected ranges come from these arguments, not from the extractor.
fn replayed_reads() -> Vec<(String, Option<u64>, Option<u64>)> {
    claude_code_request()["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_use" && block["name"] == "Read")
        .map(|block| {
            (
                block["input"]["file_path"].as_str().expect("path").to_string(),
                block["input"]["offset"].as_u64(),
                block["input"]["limit"].as_u64(),
            )
        })
        .collect()
}

/// `GET /api/v1/sessions/{session}/context-breakdown{query}` as `authorization`
/// (`None`: no credential): the status and the body.
async fn breakdown_get(
    server: &Server,
    session: &str,
    query: &str,
    authorization: Option<String>,
) -> (u16, Value) {
    let mut request = server.http.get(format!(
        "{}/api/v1/sessions/{session}/context-breakdown{query}",
        server.url()
    ));
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    let response = request.send().await.expect("the ask");
    let status = response.status().as_u16();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// How many context-breakdown asks the proxy answered, by its own log.
fn proxy_answered_asks(proxy: &Proxy) -> usize {
    proxy.output().matches("answered a context breakdown ask").count()
}

/// Every file under `dirs` whose bytes contain `needle`.
fn files_containing(dirs: &[&Path], needle: &str) -> Vec<PathBuf> {
    files_under(dirs)
        .into_iter()
        .filter(|path| {
            std::fs::read(path).is_ok_and(|bytes| {
                bytes.windows(needle.len()).any(|window| window == needle.as_bytes())
            })
        })
        .collect()
}

/// LRC-AREQ4 end to end: a recorded Claude Code session through the real
/// remote proxy, the real hub and a replay provider answers `GET
/// /api/v1/sessions/{id}/context-breakdown` with the files of its latest
/// request and their ranges. The hub queues the ask for the proxy's poll; the
/// proxy computes it where the plaintext is; the device never holds the
/// request text; nobody but the session's owner can ask; and the answer goes
/// when the capture session does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_context_breakdown_reaches_the_viewer_through_the_hub() {
    let test = "e2e_remote_proxy_context_breakdown_reaches_the_viewer_through_the_hub";
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    // The hub stops counting a stopped proxy as polling two seconds after its
    // last poll ended, not the production 45, so the 503 below comes within
    // seconds of the stop (a waiting long poll counts as polling, so a short
    // window refuses no ask while the proxy runs).
    let server = Server::start_with_poller_fresh(
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        CONTEXT_POLLER_FRESH,
    )
    .await;
    let mut provider = Provider::start_with(work.path(), Some(replay_for(BREAKDOWN_TURNS))).await;
    // A revoked device token closes its capture sessions within a second.
    let mut proxy = Proxy::start_with_args(
        &server,
        &provider,
        work.path(),
        &["--token-revalidate-interval", "1"],
        &mut log,
    )
    .await;
    let mut device = Device::new(&server);
    device.write_config(&server, Some(&proxy.url()), None);
    let script = device.dir.path().join("breakdown-script.json");
    breakdown_script(&script);
    let recording = device.dir.path().join("session.ahr");
    let run = launch(
        &mut device,
        &provider,
        LaunchOptions {
            passthrough_recording: Some(recording.clone()),
            probe_script: Some(script),
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log.check(
        run.status.success(),
        format!(
            "the recorded launch's agent played its session: {}",
            run.describe()
        ),
    );
    log.check(
        provider.seen().len() == BREAKDOWN_TURNS.len(),
        format!(
            "the provider served the session's {} requests",
            BREAKDOWN_TURNS.len()
        ),
    );

    // What the device holds once the launch has finished: every breakdown
    // request below must leave it exactly as it is (no file written, none
    // changed), whatever text the device already had.
    let device_before = file_contents(device.dir.path());

    // The AH session the capture session was opened for, and the records the
    // proxy emitted for it.
    let session = std::fs::read_dir(proxy.state_dir.join("capture-sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|entry| {
            let text = std::fs::read_to_string(entry.path().join("session.json")).ok()?;
            serde_json::from_str::<Value>(&text).ok()?["ah_session_id"]
                .as_str()
                .map(str::to_string)
        })
        .expect("the capture session's AH session");
    log.line(format!("session {session}"));
    let records = recorded_usage(&recording);
    log.check(
        records.len() == BREAKDOWN_TURNS.len(),
        format!("the recording has the two usage records: {}", records.len()),
    );
    let latest = records.last().expect("a record");
    let provider_prompt = ah_llm_usage::usage_record(latest).breakdown().prompt();
    // The request asked for the 1M window by its beta header, so the record
    // carries it (the record's window, not the price table's 200K).
    log.check(
        records.iter().all(|record| record.context_window_tokens == Some(1_000_000)),
        format!(
            "the usage records carry the 1M window the beta header asked for: {:?}",
            records.iter().map(|r| r.context_window_tokens).collect::<Vec<_>>()
        ),
    );

    // ---- the answer ----
    let owner = Some(format!("ApiKey {}", server.owner_key));
    let (status, answer) = breakdown_get(&server, &session, "", owner.clone()).await;
    log.line(format!("answer: {status} {answer}"));
    log.check(
        status == 200,
        format!("the owner's ask is answered: {answer}"),
    );
    log.check(
        answer["sessionId"] == session.as_str(),
        "the answer names the session",
    );
    log.check(
        answer["requestId"] == turn_request_id("main-2").as_str(),
        format!(
            "the answer describes the latest main request: {}",
            answer["requestId"]
        ),
    );
    log.check(
        answer["window"] == json!({"tokens": 1_000_000, "source": "record"}),
        format!("the window is the record's own: {}", answer["window"]),
    );
    let parts: u64 = answer["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|part| part["tokens"].as_u64().expect("tokens"))
        .sum();
    log.check(
        answer["prompt"]["tokens"] == provider_prompt && parts == provider_prompt,
        format!("the four parts sum to the provider's {provider_prompt} prompt tokens: {parts}"),
    );
    log.check(
        answer["counting"]["method"] == "claude-legacy-bpe"
            && answer["counting"]["estimated"] == true
            && answer["counting"]["reason"] == "proportional",
        format!(
            "a Claude request is counted by the legacy BPE, always an estimate: {}",
            answer["counting"]
        ),
    );
    // The files and their ranges come from the replayed conversation's own
    // tool calls: the two reads of a.rs (offset 10, limit 20; offset 40, limit
    // 10) are the lines 10-29 and 40-49.
    let files = answer["files"].as_array().expect("files");
    let reads = replayed_reads();
    let expected_a: Vec<Value> = reads
        .iter()
        .filter(|(path, ..)| path.ends_with("src/a.rs"))
        .map(|(_, offset, limit)| {
            let start = offset.expect("an offset");
            json!({"start": start, "end": start + limit.expect("a limit") - 1})
        })
        .collect();
    let a = files.iter().find(|file| {
        file["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("src/a.rs") && p.starts_with('/'))
    });
    log.check(
        a.is_some_and(|file| file["ranges"] == Value::Array(expected_a.clone())),
        format!("src/a.rs lists exactly the scripted reads' ranges {expected_a:?}: {a:?}"),
    );
    for (path, ..) in &reads {
        log.check(
            files.iter().any(|file| file["path"] == path.as_str()),
            format!("{path} is listed (the answer has {} files)", files.len()),
        );
    }
    log.check(
        files.iter().any(|file| {
            file["access"] == json!(["memory"])
                && file["path"].as_str().is_some_and(|p| p.ends_with("CLAUDE.md"))
        }),
        "the CLAUDE.md instructions are a memory file",
    );

    // ---- nothing of the request text left the proxy ----
    let answer_text = answer.to_string();
    log.check(
        !answer_text.contains(REQUEST_TEXT_NEEDLE),
        "the answer carries no text of the replayed request",
    );
    log.check(
        !answer_text.contains("Inspect the sources"),
        "nor of its prompt",
    );
    // The device necessarily holds the prompt it sent (the scripted input, the
    // agent's own transcript and the recording), so the device is not searched
    // for it; what must hold no text is the answer (above), the hub's store and
    // logs, and the proxy's state and output (below).
    let recording_bytes = std::fs::read(&recording).unwrap_or_default();
    log.check(
        !recording_bytes.windows(b"/tmp/ctxcap".len()).any(|w| w == b"/tmp/ctxcap"),
        "the recording holds no path or file name from the answer",
    );
    let hub_texts = {
        let pool = server.harness.db.pool();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_all(pool)
        .await
        .expect("tables");
        let mut texts = Vec::new();
        for table in tables {
            use sqlx::Row as _;
            for row in sqlx::query(&format!("SELECT * FROM \"{table}\""))
                .fetch_all(pool)
                .await
                .unwrap_or_default()
            {
                for index in 0..row.columns().len() {
                    if let Ok(Some(text)) = row.try_get::<Option<String>, _>(index) {
                        texts.push(text);
                    }
                }
            }
        }
        texts
    };
    log.check(
        hub_texts.iter().all(|text| {
            !text.contains("src/a.rs")
                && !text.contains(REQUEST_TEXT_NEEDLE)
                && !text.contains("/tmp/ctxcap")
        }),
        "the hub's database holds no path or file name from the answer",
    );
    // The proxy's own state and logs hold none either (the body is in memory only).
    let proxy_leaks = files_containing(&[&proxy.state_dir], REQUEST_TEXT_NEEDLE);
    log.check(
        proxy_leaks.is_empty(),
        format!("the proxy's state directory holds none of the request's text: {proxy_leaks:?}"),
    );
    let proxy_output = proxy.output();
    log.check(
        !proxy_output.contains(REQUEST_TEXT_NEEDLE) && !proxy_output.contains("/tmp/ctxcap"),
        "the proxy's logs hold no text, path or file name of the request",
    );
    // Counting called no provider: the replay saw the session's two requests
    // and nothing else (a `count_tokens` call would be a third).
    let paths: Vec<String> = provider
        .seen()
        .iter()
        .map(|seen| seen.head.lines().next().unwrap_or_default().to_string())
        .collect();
    log.check(
        paths.len() == BREAKDOWN_TURNS.len()
            && paths.iter().all(|line| !line.contains("count_tokens")),
        format!("the replay provider saw only the session's own requests: {paths:?}"),
    );
    log.check(
        proxy_answered_asks(&proxy) == 1,
        format!(
            "the proxy answered exactly the one ask: {}",
            proxy_answered_asks(&proxy)
        ),
    );

    // ---- who may ask, and the other codes ----
    let answered_before = proxy_answered_asks(&proxy);
    let (status, _) = breakdown_get(&server, &session, "", None).await;
    log.check(status == 401, format!("no credential is 401, got {status}"));
    let (status, body) = breakdown_get(
        &server,
        &session,
        "",
        Some(format!("ApiKey {}", server.bob_key)),
    )
    .await;
    log.check(
        status == 404 && body["code"] == "session_not_found",
        format!("another member of the organization is 404 session_not_found: {status} {body}"),
    );
    let (status, body) = breakdown_get(&server, "ses-does-not-exist", "", owner.clone()).await;
    log.check(
        status == 404 && body["code"] == "session_not_found",
        format!("a session that does not exist is the same 404: {status} {body}"),
    );
    sleep(Duration::from_millis(1500)).await;
    log.check(
        proxy_answered_asks(&proxy) == answered_before,
        "the proxy was never asked by the callers that may not ask (its log shows no new ask)",
    );
    log.check(
        provider.seen().len() == BREAKDOWN_TURNS.len(),
        "nor did the provider see anything new",
    );

    // A request that finished since the viewer's is 409 with the latest one.
    let (status, body) = breakdown_get(
        &server,
        &session,
        &format!("?requestId={}", turn_request_id("main-1")),
        owner.clone(),
    )
    .await;
    log.check(
        status == 409
            && body["code"] == "request_superseded"
            && body["latestRequestId"] == turn_request_id("main-2").as_str(),
        format!("an earlier request is 409 request_superseded naming the latest: {status} {body}"),
    );
    // The latest by name answers, from the proxy's cache (counted once).
    let (status, again) = breakdown_get(
        &server,
        &session,
        &format!("?requestId={}", turn_request_id("main-2")),
        owner.clone(),
    )
    .await;
    log.check(
        status == 200 && again["computedAtMs"] == answer["computedAtMs"],
        "the same request answers from the proxy's cache",
    );
    let (status, body) = breakdown_get(&server, &session, "?requestId=", owner.clone()).await;
    log.check(
        status == 400 && body["code"] == "invalid_request_id",
        format!("an empty requestId is 400: {status} {body}"),
    );

    // ---- the capture session ends: 410 `session_ended` for ever ----
    // The proxy closes a device's least recently used capture session when the
    // device opens one more beyond its cap (`make_room`, the per-device cap of
    // 64): the real close path, which the proxy's observer hands to the holder.
    // The device is given a second token for its own device id, which is what
    // the cap counts, and 64 sessions are opened on it; the first session of
    // the device is then the one evicted.
    let device_id = server
        .device_tokens()
        .await
        .iter()
        .find_map(|token| token["device_id"].as_str().map(str::to_string))
        .expect("the device's own device id");
    let second_token = server.issue_for(&device_id).await;
    for _ in 0..64 {
        open_capture_session(&proxy, &second_token).await;
    }
    let ended = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let (status, body) = breakdown_get(&server, &session, "", owner.clone()).await;
            if status == 410 || tokio::time::Instant::now() > deadline {
                break (status, body);
            }
            sleep(Duration::from_millis(250)).await;
        }
    };
    log.check(
        ended.0 == 410
            && ended.1["code"] == "body_unavailable"
            && ended.1["reason"] == "session_ended",
        format!(
            "after the device's cap evicts the session, the answer is 410 session_ended: {} {}",
            ended.0, ended.1
        ),
    );
    let (status, body) = breakdown_get(&server, &session, "?refresh=true", owner.clone()).await;
    log.check(
        status == 410 && body["code"] == "body_unavailable",
        format!("and for ever after, refresh included: {status} {body}"),
    );

    // ---- no proxy polling is 503 ----
    proxy.stop();
    // Wait for the event: the hub answers 503 once the stopped proxy's last
    // poll is a window old. Its poll ends when the stop drops the connection,
    // or at the latest when the poll's own 25 s wait runs out; each try is
    // cut off after a window, since an ask queued before the refusal waits
    // for a proxy that will not come.
    let stopped_at = std::time::Instant::now();
    let deadline = stopped_at
        + CONTEXT_POLLER_FRESH * 2
        + Duration::from_secs(llm_api_proxy::context_breakdown::hub::POLL_WAIT_SECS)
        + Duration::from_secs(5);
    let (status, body) = loop {
        let tried = tokio::time::timeout(
            CONTEXT_POLLER_FRESH,
            breakdown_get(&server, &session, "", owner.clone()),
        )
        .await;
        match tried {
            Ok((503, body)) => break (503, body),
            Ok(other) if std::time::Instant::now() >= deadline => break other,
            Err(_) if std::time::Instant::now() >= deadline => {
                break (0, json!({"error": "no answer within the deadline"}));
            }
            _ => sleep(Duration::from_millis(250)).await,
        }
    };
    log.line(format!(
        "the stopped proxy's answer came {:?} after the stop",
        stopped_at.elapsed()
    ));
    log.check(
        status == 503 && body["code"] == "holder_unreachable",
        format!("with no proxy polling the answer is 503 holder_unreachable: {status} {body}"),
    );
    // The breakdown requests left the device exactly as the launch did.
    let device_after = file_contents(device.dir.path());
    let changed: Vec<PathBuf> = device_after
        .iter()
        .filter(|(path, bytes)| device_before.get(*path) != Some(bytes))
        .map(|(path, _)| path.clone())
        .collect();
    log.check(
        changed.is_empty(),
        format!("the breakdown requests wrote nothing on the device: {changed:?}"),
    );
    // The device holds the prompt it sent (its scripted input, its transcript
    // and its recording), so the request text is searched for in the answer,
    // the hub, and the proxy (above), not in the device.
}

/// Every file under `dir` with its contents, for the before-and-after check.
fn file_contents(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    files_under(&[dir])
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap_or_default();
            (path, bytes)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The operator-initiated account switch (SVSB-AREQ7, ASTR-AREQ1, milestone M7)
// ---------------------------------------------------------------------------
//
// `POST /api/v1/sessions/{id}/account-switch` through the real hub, which
// queues the switch for the real remote proxy; the proxy re-binds the capture
// session for the session's next request, whose upstream credential the
// provider simulator records (counted outside the code under test). Two (and,
// for the strategies, three) proxy-host accounts with different credentials
// are enrolled; the provider replays each turn's recorded stream, with the
// unified rate-limit headers the proxy reads the accounts' headroom from.
//
// The sessions are opened directly with a device token the hub issued (as the
// device's `ah` would), and each request is its own CONNECT tunnel through the
// proxy, as an agent's requests are, so "the next request" is observable; one
// tunnel is opened before each switch and used after it, which proves a
// connection that was bound to the old account at CONNECT presents the new one
// from its next request.

/// The turns the switch tests replay.
const SWITCH_TURNS: &[(&str, &str, u64, u64)] = &[
    ("sw-1", "main", 101, 11),
    ("sw-2", "main", 102, 12),
    ("sw-3", "main", 103, 13),
    ("sw-4", "main", 104, 14),
    ("sw-5", "main", 105, 15),
    ("sw-6", "main", 106, 16),
    ("sw-7", "main", 107, 17),
    ("sw-8", "main", 108, 18),
    ("sw-9", "main", 109, 19),
    ("sw-10", "main", 110, 20),
    ("sw-11", "main", 111, 21),
    ("sw-12", "main", 112, 22),
];

/// A third enrolled proxy-host account, with its own credential, for the
/// strategies (added to the host's registry while it runs).
const HOST_THIRD_ACCOUNT: &str = "host-claude-third";
const HOST_THIRD_KEY: &str = "sk-ant-api03-fake-remote-e2e-proxy-host-third-key";

/// [`replay_for`] with the 5-hour share of each turn chosen (`used`, as the
/// provider states it: a fraction) and its reset three hours from now, so the
/// proxy's limit book reads a known headroom for the account that served it.
fn replay_with_use(turns: &[(&str, &str)]) -> ReplayAnswers {
    let reset = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        + 3 * 3600)
        .to_string();
    let weekly_reset = (reset.parse::<u64>().expect("seconds") + 4 * 86_400).to_string();
    let answers = turns
        .iter()
        .map(|(turn, used)| {
            let body = ANTHROPIC_STREAM
                .replace(FIXTURE_MESSAGE_ID, &format!("msg_e2e_{turn}"))
                .replace("\"input_tokens\":3,", "\"input_tokens\":100,");
            let headers = vec![
                ("request-id".to_string(), turn_request_id(turn)),
                (
                    "anthropic-ratelimit-unified-5h-status".to_string(),
                    "allowed".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-utilization".to_string(),
                    (*used).to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset".to_string(),
                    reset.clone(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-status".to_string(),
                    "allowed".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-utilization".to_string(),
                    "0.10".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-7d-reset".to_string(),
                    weekly_reset.clone(),
                ),
            ];
            (turn.to_string(), (headers, body))
        })
        .collect();
    Arc::new(answers)
}

/// `POST /.well-known/agent-harbor/capture-sessions` with `token` and `body`:
/// the status and the JSON answer.
async fn open_session_with(proxy: &Proxy, token: &str, body: Value) -> (u16, Value) {
    let mut tls = listener_tls(proxy).await;
    let body = body.to_string();
    tls.write_all(
        format!(
            "POST /.well-known/agent-harbor/capture-sessions HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n\
             Proxy-Authorization: Bearer {token}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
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
    let body = text.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or_default();
    (
        status_of(&text),
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    )
}

type Tunnel = tokio_rustls::client::TlsStream<tokio_rustls::client::TlsStream<TcpStream>>;

/// A CONNECT tunnel to the provider host for capture session `capture`, with
/// its TLS handshake done and no request sent: its connection is bound to the
/// session's account as it is now.
async fn tunnel_for(proxy: &Proxy, capture: &str, token: &str) -> Tunnel {
    let (head, tunnel) = direct_connect(proxy, Some(&basic(capture, token))).await;
    assert_eq!(status_of(&head), 200, "CONNECT: {head:?}");
    TlsConnector::from(client_config(&proxy.ca_pem()))
        .connect(
            ServerName::try_from(PROVIDER_HOST).expect("name"),
            tunnel.expect("the tunnel"),
        )
        .await
        .expect("TLS through the tunnel")
}

/// One request of replayed turn `turn` through `tunnel`: the status it got.
async fn send_turn(tunnel: &mut Tunnel, turn: &str) -> u16 {
    let body = r#"{"model":"claude-sonnet-4-5","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    tunnel
        .write_all(
            format!(
                "POST /v1/messages HTTP/1.1\r\nHost: {PROVIDER_HOST}\r\nx-api-key: {PLACEHOLDER}\r\n\
                 anthropic-version: 2023-06-01\r\nx-e2e-turn: {turn}\r\n\
                 content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("write request");
    tunnel.flush().await.expect("flush");
    status_of(&response_head(tunnel).await)
}

/// A request of `turn` on a fresh tunnel, as a session's next request is.
async fn request_turn(proxy: &Proxy, capture: &str, token: &str, turn: &str) -> u16 {
    let mut tunnel = tunnel_for(proxy, capture, token).await;
    send_turn(&mut tunnel, turn).await
}

/// The credential the provider received on the request of `turn`.
fn key_of_turn(provider: &mut Provider, turn: &str) -> Vec<String> {
    provider
        .seen()
        .iter()
        .find(|seen| seen.header_values("x-e2e-turn") == [turn])
        .map(|seen| seen.header_values("x-api-key"))
        .unwrap_or_default()
}

/// `POST /api/v1/sessions/{session}/account-switch` with `body` as
/// `authorization` (`None`: no credential): the status and the answer.
async fn switch_post(
    server: &Server,
    session: &str,
    body: Option<&str>,
    authorization: Option<String>,
) -> (u16, Value) {
    let mut request = server.http.post(format!(
        "{}/api/v1/sessions/{session}/account-switch",
        server.url()
    ));
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    if let Some(body) = body {
        request = request.header("content-type", "application/json").body(body.to_string());
    }
    let response = request.send().await.expect("the switch");
    let status = response.status().as_u16();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// [`switch_post`] as the session's owner, retried while the hub does not yet
/// know the session (`404`) or a polling proxy (`503`), which the first switch
/// of a test can meet before the proxy's opening notice for the session and its
/// first poll arrive. Every later switch of a test is answered at once.
async fn switch_as_owner(
    server: &Server,
    session: &str,
    body: Option<&str>,
    log: &mut TestLog,
) -> (u16, Value) {
    let owner = Some(format!("ApiKey {}", server.owner_key));
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        let (status, answer) = switch_post(server, session, body, owner.clone()).await;
        if !matches!(status, 404 | 503) || tokio::time::Instant::now() >= deadline {
            log.line(format!("switch {body:?}: {status} {answer}"));
            return (status, answer);
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// The `account_switched` events the proxy logged for capture session
/// `capture`, as (from, to, reason).
fn logged_switches(proxy: &Proxy, capture: &str) -> Vec<(String, String, String)> {
    std::fs::read_to_string(
        proxy.state_dir.join("capture-sessions").join(capture).join("events.jsonl"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter(|event| event["event"] == "account_switched")
    .map(|event| {
        let text = |name: &str| event[name].as_str().unwrap_or_default().to_string();
        (text("from_account"), text("account"), text("reason"))
    })
    .collect()
}

/// The account the proxy records the session on now.
fn bound_account(proxy: &Proxy, capture: &str) -> String {
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(
            proxy.state_dir.join("capture-sessions").join(capture).join("session.json"),
        )
        .expect("session.json"),
    )
    .expect("session record");
    record["account"].as_str().unwrap_or_default().to_string()
}

/// Seed the hub's account-limits store with the 5-hour observations of
/// `account_id` (`<agent>:<name>`): `used` percent each at the given minutes
/// before `base_ms`, from `device`, with the window resetting three hours after
/// `base_ms`.
async fn seed_fleet_burn(
    server: &Server,
    device: &str,
    account_id: &str,
    base_ms: i64,
    points: &[(f64, i64)],
) {
    use ah_account_limits::{
        LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
        WindowStatus, WindowValues,
    };
    for (used, minutes_ago) in points {
        let observed_at_ms = base_ms - minutes_ago * 60_000;
        let observation = WindowObservation {
            values: WindowValues {
                account_id: account_id.to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: Some("5-hour window".to_string()),
                used_percent: Some(*used),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(base_ms + 3 * 3_600_000),
                window_seconds: None,
                observed_at_ms,
                source: LimitSource::ProxyHeader,
                source_detail: Some("anthropic-ratelimit-unified".to_string()),
                device_id: device.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: ResetBasis::Absolute,
        };
        ah_local_db::AccountLimitStore::new(server.harness.db.pool())
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &observation,
                None,
                chrono::Utc::now().timestamp_millis(),
            )
            .await
            .expect("record the fleet's observation");
    }
}

/// `GET /api/v1/account-limits/{account_id}` as the owner: the account's
/// `now_ms` and its `runway.rolling_5h`.
async fn runway_of(server: &Server, account_id: &str) -> (i64, Value) {
    let response = server
        .http
        .get(format!(
            "{}/api/v1/account-limits/{}",
            server.url(),
            account_id.replace(':', "%3A")
        ))
        .header("authorization", format!("ApiKey {}", server.owner_key))
        .send()
        .await
        .expect("the account's limits");
    assert_eq!(
        response.status().as_u16(),
        200,
        "account limits of {account_id}"
    );
    let account: Value = response.json().await.expect("JSON");
    (
        account["now_ms"]
            .as_i64()
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
        account["runway"]["rolling_5h"].clone(),
    )
}

/// SVSB-AREQ7 and ASTR-AREQ1 end to end. A session on the proxy host's default
/// account is switched, in turn, to a named account (`target_account`), to the
/// scored selection's account (no body: `balanced`) and with strategy `auto`
/// (answered as `balanced`); the next request of each, on a connection that was
/// opened before the switch too, carries the other account's credential, which
/// the provider simulator records. The response names `previous_account`,
/// `account` and, for an automatic choice, `strategy`; the hub's runway for the
/// session's account follows the account; a body naming both a target and a
/// strategy and an unknown strategy are `400` and move nothing; the proxy logs
/// each switch with reason `operator`.
///
/// Vacuity guards: the two enrolled accounts have different credentials (the
/// constants differ and each is seen), and the request before each switch
/// carried the credential the switch then replaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_account_switch_moves_the_next_request_to_the_chosen_account() {
    let test = "e2e_remote_proxy_account_switch_moves_the_next_request";
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    let server = Server::start_with_scopes(&[ah_local_db::LLM_USAGE_WRITE_SCOPE]).await;
    let mut provider = Provider::start_with(work.path(), Some(replay_for(SWITCH_TURNS))).await;
    let proxy = Proxy::start(&server, &provider, work.path(), &mut log).await;
    log.check(
        HOST_CLAUDE_KEY != HOST_TEAM_KEY,
        "the two enrolled accounts have different credentials",
    );
    let token = server.issue_for(&uuid::Uuid::new_v4().simple().to_string()).await;
    let session = "e2e-switch-1";
    let (status, opened) = open_session_with(
        &proxy,
        &token,
        json!({"ah_session_id": session, "agent": "claude"}),
    )
    .await;
    log.check(
        status == 201 && opened["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the session opens on the proxy host's default account: {status} {opened}"),
    );
    let capture = opened["capture_session_id"].as_str().expect("capture id").to_string();

    // The fleet's burn of the two accounts, which the hub's runway reads: the
    // default account at 1 point a minute (60 an hour) and 40 % used, so 60
    // minutes left; the other at half a point a minute (30 an hour) and 20 %
    // used, so 160 minutes left. Another device reported the middle reading.
    let base = chrono::Utc::now().timestamp_millis();
    seed_fleet_burn(
        &server,
        "dev-a",
        "claude:host-claude",
        base,
        &[(20.0, 20), (40.0, 0)],
    )
    .await;
    seed_fleet_burn(&server, "dev-b", "claude:host-claude", base, &[(30.0, 10)]).await;
    seed_fleet_burn(
        &server,
        "dev-a",
        "claude:host-claude-team",
        base,
        &[(10.0, 20), (15.0, 10), (20.0, 0)],
    )
    .await;

    // Before: the default account's credential, on the session's first request
    // and on a connection opened now (bound to it at CONNECT).
    log.check(
        request_turn(&proxy, &capture, &token, "sw-1").await == 200
            && key_of_turn(&mut provider, "sw-1") == [HOST_CLAUDE_KEY],
        "the first request carries the default account's credential",
    );
    let mut before_switch = tunnel_for(&proxy, &capture, &token).await;

    // 1. A named target.
    let (status, answer) = switch_as_owner(
        &server,
        session,
        Some(&json!({"target_account": HOST_TEAM_ACCOUNT}).to_string()),
        &mut log,
    )
    .await;
    log.check(
        status == 200
            && answer
                == json!({"previous_account": HOST_CLAUDE_ACCOUNT, "account": HOST_TEAM_ACCOUNT}),
        format!("a named target answers its accounts and no strategy: {status} {answer}"),
    );
    log.check(
        send_turn(&mut before_switch, "sw-2").await == 200
            && key_of_turn(&mut provider, "sw-2") == [HOST_TEAM_KEY],
        "a connection opened before the switch presents the new account from its next request",
    );
    log.check(
        request_turn(&proxy, &capture, &token, "sw-3").await == 200
            && key_of_turn(&mut provider, "sw-3") == [HOST_TEAM_KEY],
        "a new connection carries the new account's credential",
    );
    let (now, runway) = runway_of(&server, "claude:host-claude-team").await;
    log.check(
        runway["state"] == "exhausts_at"
            && runway["at_ms"]
                .as_i64()
                .is_some_and(|at| (at - (now + 160 * 60_000)).abs() < 30_000),
        format!("the runway follows the session to its new account (160 minutes): {runway}"),
    );

    // 2. No target and no strategy: `balanced`, the scored selection, which
    // can only choose the other account (the current one is excluded).
    let mut before_switch = tunnel_for(&proxy, &capture, &token).await;
    let (status, answer) = switch_as_owner(&server, session, None, &mut log).await;
    log.check(
        status == 200
            && answer
                == json!({
                    "previous_account": HOST_TEAM_ACCOUNT,
                    "account": HOST_CLAUDE_ACCOUNT,
                    "strategy": "balanced"
                }),
        format!("no body is the default strategy and names it: {status} {answer}"),
    );
    log.check(
        send_turn(&mut before_switch, "sw-4").await == 200
            && key_of_turn(&mut provider, "sw-4") == [HOST_CLAUDE_KEY],
        "the next request carries the scored selection's account",
    );
    let (now, runway) = runway_of(&server, "claude:host-claude").await;
    log.check(
        runway["state"] == "exhausts_at"
            && runway["at_ms"]
                .as_i64()
                .is_some_and(|at| (at - (now + 60 * 60_000)).abs() < 30_000),
        format!("the runway follows the session back (60 minutes): {runway}"),
    );

    // 3. `auto`: the alias of `balanced`, answered as `balanced`.
    let mut before_switch = tunnel_for(&proxy, &capture, &token).await;
    let (status, answer) =
        switch_as_owner(&server, session, Some(r#"{"strategy":"auto"}"#), &mut log).await;
    log.check(
        status == 200
            && answer
                == json!({
                    "previous_account": HOST_CLAUDE_ACCOUNT,
                    "account": HOST_TEAM_ACCOUNT,
                    "strategy": "balanced"
                }),
        format!("auto is answered as balanced: {status} {answer}"),
    );
    log.check(
        send_turn(&mut before_switch, "sw-5").await == 200
            && key_of_turn(&mut provider, "sw-5") == [HOST_TEAM_KEY],
        "the next request carries the account auto chose",
    );

    // 4. A body naming both, and an unknown strategy: 400, listing what the
    // host serves, and nothing moves.
    let served = json!(["balanced", "highest-limit", "round-robin"]);
    for (body, error) in [
        (
            json!({"target_account": HOST_CLAUDE_ACCOUNT, "strategy": "balanced"}).to_string(),
            "target_and_strategy",
        ),
        (
            json!({"strategy": "cheapest"}).to_string(),
            "unknown_strategy",
        ),
    ] {
        let (status, answer) = switch_as_owner(&server, session, Some(&body), &mut log).await;
        log.check(
            status == 400 && answer["error"] == error && answer["strategies"] == served,
            format!("{body} is 400 {error} naming the served strategies: {status} {answer}"),
        );
    }
    log.check(
        request_turn(&proxy, &capture, &token, "sw-6").await == 200
            && key_of_turn(&mut provider, "sw-6") == [HOST_TEAM_KEY]
            && bound_account(&proxy, &capture) == HOST_TEAM_ACCOUNT,
        "after the refused requests the session is still on the account of the last switch",
    );

    // The proxy logged exactly the three switches, as the operator's.
    let switches = logged_switches(&proxy, &capture);
    log.check(
        switches
            == [
                (HOST_CLAUDE_ACCOUNT, HOST_TEAM_ACCOUNT, "operator"),
                (HOST_TEAM_ACCOUNT, HOST_CLAUDE_ACCOUNT, "operator"),
                (HOST_CLAUDE_ACCOUNT, HOST_TEAM_ACCOUNT, "operator"),
            ]
            .map(|(from, to, reason)| (from.to_string(), to.to_string(), reason.to_string())),
        format!("the proxy logged the switches with reason operator: {switches:?}"),
    );

    // The session's owner alone: no credential is 401, another member 404.
    let (status, _) = switch_post(&server, session, Some("{}"), None).await;
    log.check(status == 401, format!("no credential is 401: {status}"));
    let (status, _) = switch_post(
        &server,
        session,
        Some("{}"),
        Some(format!("ApiKey {}", server.bob_key)),
    )
    .await;
    log.check(status == 404, format!("another member is 404: {status}"));
    log.check(
        bound_account(&proxy, &capture) == HOST_TEAM_ACCOUNT,
        "neither of them moved the session",
    );
}

/// The refusals, with a negative control each: a session opened with a named
/// account (`--account`) refuses every switch with `409 pinned` and its next
/// request keeps its credential; a target the session's policy does not permit,
/// an account the proxy host does not hold and the session's own account are
/// `409 target_not_permitted`; a strategy with no permitted alternate is `409
/// no_alternate`. Nothing moves, and the proxy logs no switch.
///
/// Vacuity guard: the same switch on an unnamed, ungoverned session of the same
/// proxy moves its next request to the other account, so the refusals are
/// the refusals of the code under test and not a switch that cannot work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_account_switch_refuses_pinned_and_unpermitted() {
    let test = "e2e_remote_proxy_account_switch_refuses_pinned_and_unpermitted";
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    let server = Server::start_with_scopes(&[ah_local_db::LLM_USAGE_WRITE_SCOPE]).await;
    let mut provider = Provider::start_with(work.path(), Some(replay_for(SWITCH_TURNS))).await;
    let proxy = Proxy::start(&server, &provider, work.path(), &mut log).await;
    let token = server.issue_for(&uuid::Uuid::new_v4().simple().to_string()).await;
    let owner = Some(format!("ApiKey {}", server.owner_key));

    // An ordinary session, for the vacuity guard. It opens FIRST: a new
    // binding is held to its account's bound (`new_binding_bound`: the
    // configured cap, or min(cap, 2) while the account's gate has no limit
    // data, as here), and a hint naming an account already at that bound is
    // not honoured, so opened after the governed and the pinned sessions it
    // would spill to the other account (a4ea62df8e) and the guard's switch
    // would name its own account. The pinned session is named, which the
    // bound does not measure, and the governed one is the second binding,
    // within it.
    let (status, free) = open_session_with(
        &proxy,
        &token,
        // Started on the account the switch leaves by the device's hint (the
        // scored selection could otherwise put it on either account), and not
        // named.
        json!({
            "ah_session_id": "e2e-switch-free", "agent": "claude",
            "associated_account": HOST_CLAUDE_ACCOUNT
        }),
    )
    .await;
    log.check(
        status == 201 && free["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the ordinary session opens on the account its hint names: {status} {free}"),
    );
    let free_capture = free["capture_session_id"].as_str().expect("id").to_string();

    // A pinned session: named at launch.
    let (status, pinned) = open_session_with(
        &proxy,
        &token,
        json!({"ah_session_id": "e2e-switch-pinned", "agent": "claude", "account": HOST_CLAUDE_ACCOUNT}),
    )
    .await;
    log.check(
        status == 201 && pinned["selection_reason"] == "named",
        format!("the named session opens: {status} {pinned}"),
    );
    let pinned_capture = pinned["capture_session_id"].as_str().expect("id").to_string();
    // A governed session: the policy permits only the default account.
    let (status, governed) = open_session_with(
        &proxy,
        &token,
        json!({
            "ah_session_id": "e2e-switch-governed", "agent": "claude",
            "llm_policy": {"repositories": [
                {"id": "governed-repo", "account_sets": [[HOST_CLAUDE_ACCOUNT]]}
            ]}
        }),
    )
    .await;
    log.check(
        status == 201 && governed["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the governed session opens on the permitted account: {status} {governed}"),
    );
    let governed_capture = governed["capture_session_id"].as_str().expect("id").to_string();

    // Wait until the hub knows the sessions and the proxy polls (the guard
    // is the first switch, which must succeed).
    let (status, answer) = switch_as_owner(
        &server,
        "e2e-switch-free",
        Some(&json!({"target_account": HOST_TEAM_ACCOUNT}).to_string()),
        &mut log,
    )
    .await;
    log.check(
        status == 200 && answer["account"] == HOST_TEAM_ACCOUNT,
        format!("vacuity guard: an ordinary session is switched: {status} {answer}"),
    );
    log.check(
        request_turn(&proxy, &free_capture, &token, "sw-1").await == 200
            && key_of_turn(&mut provider, "sw-1") == [HOST_TEAM_KEY],
        "vacuity guard: its next request carries the other account's credential",
    );

    // Pinned: 409 whatever the body names.
    for body in [
        json!({"target_account": HOST_TEAM_ACCOUNT}).to_string(),
        json!({"strategy": "balanced"}).to_string(),
        "{}".to_string(),
    ] {
        let (status, answer) =
            switch_post(&server, "e2e-switch-pinned", Some(&body), owner.clone()).await;
        log.check(
            status == 409 && answer["reason"] == "pinned",
            format!("a pinned session refuses {body}: {status} {answer}"),
        );
    }
    log.check(
        request_turn(&proxy, &pinned_capture, &token, "sw-2").await == 200
            && key_of_turn(&mut provider, "sw-2") == [HOST_CLAUDE_KEY]
            && bound_account(&proxy, &pinned_capture) == HOST_CLAUDE_ACCOUNT,
        "the pinned session's next request keeps its credential",
    );

    // Governed: a target outside the policy, one the host does not hold, and
    // the session's own account.
    for target in [HOST_TEAM_ACCOUNT, "no-such-account", HOST_CLAUDE_ACCOUNT] {
        let (status, answer) = switch_post(
            &server,
            "e2e-switch-governed",
            Some(&json!({"target_account": target}).to_string()),
            owner.clone(),
        )
        .await;
        log.check(
            status == 409 && answer["reason"] == "target_not_permitted",
            format!("target {target} is not permitted: {status} {answer}"),
        );
    }
    // No permitted alternate: an automatic choice has nowhere to go.
    for body in [
        "{}",
        r#"{"strategy":"highest-limit"}"#,
        r#"{"strategy":"round-robin"}"#,
    ] {
        let (status, answer) =
            switch_post(&server, "e2e-switch-governed", Some(body), owner.clone()).await;
        log.check(
            status == 409 && answer["reason"] == "no_alternate",
            format!("{body} has no permitted alternate: {status} {answer}"),
        );
    }
    log.check(
        request_turn(&proxy, &governed_capture, &token, "sw-3").await == 200
            && key_of_turn(&mut provider, "sw-3") == [HOST_CLAUDE_KEY]
            && bound_account(&proxy, &governed_capture) == HOST_CLAUDE_ACCOUNT,
        "the governed session's next request keeps its credential",
    );
    for capture in [&pinned_capture, &governed_capture] {
        log.check(
            logged_switches(&proxy, capture).is_empty(),
            "a refused switch is logged nowhere",
        );
    }
}

/// ASTR-AREQ1 through the hub: three enrolled accounts of known headroom (the
/// default account 0.7 left, the second 0.6, the third 0.9) are used by three
/// named sessions in the order second, third, default, so the second was used
/// least recently and the default account most recently. Every switch below is
/// one the scored selection (`balanced`) would answer differently, because it
/// prefers the host's default account whenever it is a candidate:
///
/// - from the second account, `highest-limit` moves the session's next request
///   to the third (the most headroom among the candidates), not the default;
/// - from the third, `round-robin` moves it to the second (used least
///   recently among the candidates), not the default;
/// - from the second, `balanced` (the control that the scored selection is
///   what the strategies differ from) moves it to the default account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_account_switch_by_strategy_orders_by_headroom_and_recency() {
    let test = "e2e_remote_proxy_account_switch_by_strategy";
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("work");
    let server = Server::start_with_scopes(&[ah_local_db::LLM_USAGE_WRITE_SCOPE]).await;
    let mut provider = Provider::start_with(
        work.path(),
        Some(replay_with_use(&[
            // What each turn reports is the share used of the account that
            // serves it: the second account 0.40 (0.6 left), the third 0.10
            // (0.9 left), the default account 0.30 (0.7 left).
            ("sw-1", "0.40"),
            ("sw-2", "0.10"),
            ("sw-3", "0.30"),
            ("sw-4", "0.10"),
            ("sw-5", "0.40"),
            ("sw-6", "0.30"),
        ])),
    )
    .await;
    let proxy = Proxy::start(&server, &provider, work.path(), &mut log).await;
    // The third enrolled account, added to the running host's registry.
    {
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(work.path().join("proxy-host-credentials")),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        let account = ah_credentials::Account::new(
            HOST_THIRD_ACCOUNT.to_string(),
            ah_credentials::AgentSoftware::Claude,
        );
        registry.add_account(account.clone()).await.expect("add account");
        registry.save().await.expect("save registry");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "ANTHROPIC_API_KEY": HOST_THIRD_KEY }),
            None,
            None,
        )
        .await
        .expect("write account credentials");
    }
    let token = server.issue_for(&uuid::Uuid::new_v4().simple().to_string()).await;

    // The three accounts are used, in this order, by named sessions: the
    // limit book reads each one's headroom from the provider's headers, and
    // the proxy host knows which was used least recently.
    let mut used = Vec::new();
    for (index, (account, turn, key)) in [
        (HOST_TEAM_ACCOUNT, "sw-1", HOST_TEAM_KEY),
        (HOST_THIRD_ACCOUNT, "sw-2", HOST_THIRD_KEY),
        (HOST_CLAUDE_ACCOUNT, "sw-3", HOST_CLAUDE_KEY),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, opened) = open_session_with(
            &proxy,
            &token,
            json!({"ah_session_id": format!("e2e-switch-seed-{index}"), "agent": "claude", "account": account}),
        )
        .await;
        log.check(
            status == 201,
            format!("the named session of {account}: {status} {opened}"),
        );
        let capture = opened["capture_session_id"].as_str().expect("id").to_string();
        log.check(
            request_turn(&proxy, &capture, &token, turn).await == 200
                && key_of_turn(&mut provider, turn) == [key],
            format!("{account} is used and seen with its own credential"),
        );
        used.push(capture);
        sleep(Duration::from_millis(30)).await;
    }

    // The session to switch: not named (so it may be switched), started on the
    // second account by the device's hint (step 3 of the selection).
    let session = "e2e-switch-strategy";
    let (status, opened) = open_session_with(
        &proxy,
        &token,
        json!({
            "ah_session_id": session, "agent": "claude",
            "associated_account": HOST_TEAM_ACCOUNT
        }),
    )
    .await;
    log.check(
        status == 201
            && opened["account"] == HOST_TEAM_ACCOUNT
            && opened["selection_reason"] == "associated_account",
        format!("the session opens on the hinted account, not named: {status} {opened}"),
    );
    let capture = opened["capture_session_id"].as_str().expect("id").to_string();

    // highest-limit from the second account: the third (0.9 left), not the
    // default account (0.7 left) the scored selection prefers.
    let (status, answer) = switch_as_owner(
        &server,
        session,
        Some(r#"{"strategy":"highest-limit"}"#),
        &mut log,
    )
    .await;
    log.check(
        status == 200
            && answer
                == json!({
                    "previous_account": HOST_TEAM_ACCOUNT,
                    "account": HOST_THIRD_ACCOUNT,
                    "strategy": "highest-limit"
                }),
        format!("highest-limit chooses the account with the most headroom: {status} {answer}"),
    );
    log.check(
        request_turn(&proxy, &capture, &token, "sw-4").await == 200
            && key_of_turn(&mut provider, "sw-4") == [HOST_THIRD_KEY],
        "the next request carries the third account's credential",
    );
    sleep(Duration::from_millis(30)).await;

    // round-robin from the third account: the second (used first) before the
    // default account (used last), which the scored selection prefers.
    let (status, answer) = switch_as_owner(
        &server,
        session,
        Some(r#"{"strategy":"round-robin"}"#),
        &mut log,
    )
    .await;
    log.check(
        status == 200
            && answer
                == json!({
                    "previous_account": HOST_THIRD_ACCOUNT,
                    "account": HOST_TEAM_ACCOUNT,
                    "strategy": "round-robin"
                }),
        format!("round-robin chooses the least recently used account: {status} {answer}"),
    );
    log.check(
        request_turn(&proxy, &capture, &token, "sw-5").await == 200
            && key_of_turn(&mut provider, "sw-5") == [HOST_TEAM_KEY],
        "the next request carries the second account's credential",
    );
    sleep(Duration::from_millis(30)).await;

    // Control: from the second account again, the scored selection (no
    // strategy) is what the strategies above differ from; it takes the host's
    // default account, which neither strategy chose. This makes the test fail
    // when a strategy is ignored.
    let (status, answer) = switch_as_owner(&server, session, Some("{}"), &mut log).await;
    log.check(
        status == 200
            && answer
                == json!({
                    "previous_account": HOST_TEAM_ACCOUNT,
                    "account": HOST_CLAUDE_ACCOUNT,
                    "strategy": "balanced"
                }),
        format!("the scored selection prefers the default account: {status} {answer}"),
    );
    log.check(
        request_turn(&proxy, &capture, &token, "sw-6").await == 200
            && key_of_turn(&mut provider, "sw-6") == [HOST_CLAUDE_KEY],
        "the next request carries the default account's credential",
    );
}

/// The account the fleet's observations are recorded for: the proxy host's
/// default account, which serves the session ([`HOST_CLAUDE_ACCOUNT`]).
const FLEET_ACCOUNT_ID: &str = "claude:host-claude";
/// An account the hub also knows, which the session could move to.
const FLEET_ALTERNATE_ID: &str = "claude:host-claude-team";

/// The words of `text` that follow `⟳ ` on its status row: `1h40m`,
/// `resets 2h`. The segment ends at the next widget's separator: `•` inside
/// a group, or the two or more blank columns before a docked widget or the
/// next group (`specs/Session-Viewer-Status-Bar.md`, the status row's
/// template: "Adjacent widgets in a group are separated by `•`").
fn runway_words(screen: &str) -> Option<String> {
    screen.lines().find_map(|line| line.split_once('\u{27f3}')).map(|(_, rest)| {
        let rest = rest.trim_start();
        let end = [rest.find('\u{2022}'), rest.find("  ")]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(rest.len());
        rest[..end].trim().to_string()
    })
}

/// The minutes in a duration the account limits page words (`1h40m`, `2h`,
/// `45m`).
fn duration_minutes(text: &str) -> Option<i64> {
    let mut minutes = 0;
    let mut number = String::new();
    for c in text.chars() {
        match c {
            '0'..='9' => number.push(c),
            'h' => minutes += std::mem::take(&mut number).parse::<i64>().ok()? * 60,
            'm' => minutes += std::mem::take(&mut number).parse::<i64>().ok()?,
            _ => return None,
        }
    }
    number.is_empty().then_some(minutes)
}

/// SVSB-AREQ7 and AL-AREQ13 end to end, in the session viewer's pseudo-
/// terminal: a recorded launch through the real remote proxy, the real hub
/// and a replayed provider, its live viewer (the real `ah` recorder) in a
/// pseudo-terminal this test owns and reads as a terminal does (vt100).
///
/// The fleet's observations of the session's account are seeded into the hub
/// (two 5-hour readings, 45 % twelve minutes and 50 % two minutes before the
/// launch, from a device other than the session's): 5 points in 10 minutes
/// are 30 percentage points an hour, so at 50 % used the hub serves a runway
/// of (100 - 50) / 30 hours, 100 minutes. The test reads what the hub serves
/// for the account over HTTP and checks the screen against that, and against
/// the 100 minutes it worked out from the seeds: the status row ends in `⟳`
/// and that runway (the viewer counts down against the hub's instant, so it
/// reads 98 to 100 minutes); the leader's row lists `a Account` after
/// `$ Cost`; the leader followed by `a` opens the popup with the account, its
/// 5-hour window's utilization, burn rate and runway as served, and the
/// alternates the hub's account picker serves.
///
/// The viewer asks the hub with the launch's own credential
/// (`HubUsageSource::account_source`); a hub that refused it would leave the
/// segment off the row and fail the first step.
///
/// Vacuity guards: the screen is read after the live view counted the
/// session's four requests (the account is known from them), the runway the
/// screen shows is compared with the hub's own served answer and with the
/// seeds' arithmetic, and the alternate named on the screen must be the one
/// the picker answered for the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_runway_and_account_popup_reach_the_live_view() {
    let UsageSession {
        mut log,
        server,
        live,
        screens,
        session_id,
        served,
        ..
    } = usage_session_with(
        "e2e_remote_proxy_runway_and_account_popup_reach_the_live_view",
        &[ah_local_db::LLM_USAGE_WRITE_SCOPE],
        UsageRecorder::LiveView {
            expect_counted: USAGE_TURNS.len(),
        },
        USAGE_TURNS,
        LiveExtras {
            fleet_burn: vec![
                (
                    FLEET_ACCOUNT_ID,
                    "other-device",
                    vec![(45.0, 12), (50.0, 2)],
                ),
                (FLEET_ALTERNATE_ID, "other-device", vec![(20.0, 2)]),
            ],
            script: vec![
                LiveStep {
                    label: "row",
                    send: Vec::new(),
                    wait_for: "\u{27f3}".to_string(),
                },
                LiveStep {
                    label: "leader",
                    // 0x1E, the leader (`Ctrl+6`).
                    send: vec![0x1e],
                    wait_for: "a Account".to_string(),
                },
                LiveStep {
                    label: "popup",
                    send: b"a".to_vec(),
                    wait_for: "5-hour window".to_string(),
                },
                LiveStep {
                    label: "alternates",
                    send: Vec::new(),
                    wait_for: HOST_TEAM_ACCOUNT.to_string(),
                },
            ],
            // The runway is not in the default templates (SVSB-AREQ17,
            // operator 2026-12-02); a template may name it, as here. This
            // is the live view's default (`StatusView::NativeLive`) with
            // `{runway}` added, at the highest priority so a narrow terminal
            // keeps it.
            status_template: Some(
                "{leader:5} {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} \
                 {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} {runway:99} \
                 {halts:70} {changes:65} {shared:60}",
            ),
        },
    )
    .await;
    log.check(
        served == USAGE_TURNS.len(),
        format!("the provider served the {served} requests"),
    );
    log.check(
        live.last().is_some_and(|line| line.counted == USAGE_TURNS.len()),
        format!("the live view counted the session's requests: {live:?}"),
    );
    for (label, text) in &screens {
        log.line(format!("--- screen after {label} ---\n{text}"));
    }
    log.check(
        screens.len() == 4,
        format!("the script ran its four steps: {}", screens.len()),
    );
    let screen = |label: &str| {
        screens
            .iter()
            .find(|(step, _)| step == label)
            .map(|(_, text)| text.as_str())
            .unwrap_or_default()
    };

    // What the hub serves for the account, read over HTTP as the owner.
    let (now_ms, served_runway) = runway_of(&server, FLEET_ACCOUNT_ID).await;
    log.line(format!("the hub serves {served_runway} at {now_ms}"));
    log.check(
        served_runway["state"] == "exhausts_at"
            && served_runway["rate_pct_per_hour"]
                .as_f64()
                .is_some_and(|rate| (rate - 30.0).abs() < 0.5),
        format!("the hub serves a runway at 30 %/h: {served_runway}"),
    );
    let at_ms = served_runway["at_ms"].as_i64().unwrap_or_default();
    let served_minutes = (at_ms - now_ms) / 60_000;
    log.check(
        (99..=101).contains(&served_minutes),
        format!("(100 - 50) / 30 per hour is 100 minutes; the hub serves {served_minutes}"),
    );

    // The status row's segment (step "row").
    let words = runway_words(screen("row")).unwrap_or_default();
    log.line(format!("the segment reads {words:?}"));
    log.check(
        duration_minutes(&words).is_some_and(|minutes| (97..=100).contains(&minutes)),
        format!("the segment counts down the hub's runway of about 100 minutes: {words:?}"),
    );

    // The leader-mode row (step "leader"): `a Account` follows `$ Cost`.
    log.check(
        screen("leader").contains("$ Cost   a Account   "),
        "the leader-mode row lists a Account after $ Cost",
    );

    // The popup (steps "popup" and "alternates").
    let popup = screen("alternates");
    for expected in [
        " Account ",
        HOST_CLAUDE_ACCOUNT,
        "5-hour window",
        "Used",
        "50%",
        "Burn rate",
        "30.0%/h",
        "Runway",
        "Alternates",
    ] {
        log.check(
            popup.contains(expected),
            format!("the popup shows {expected:?}"),
        );
    }
    // The alternates are the ones the hub's account picker answers for the
    // session, the choosable ones.
    let picker: Value = server
        .http
        .get(format!(
            "{}/api/v1/account-picker?agent=claude&sessionId={session_id}",
            server.url()
        ))
        .header("authorization", format!("ApiKey {}", server.owner_key))
        .send()
        .await
        .expect("the picker")
        .json()
        .await
        .expect("JSON");
    log.line(format!("the picker answers {picker}"));
    let choosable: Vec<&str> = picker["accounts"]
        .as_array()
        .map(|accounts| {
            accounts
                .iter()
                // The session has ended, so the picker marks no account
                // current now: the session's own account is left out here.
                .filter(|account| account["disabled"].is_null())
                .filter_map(|account| account["account"].as_str())
                .filter(|name| *name != HOST_CLAUDE_ACCOUNT)
                .collect()
        })
        .unwrap_or_default();
    log.check(
        choosable == [HOST_TEAM_ACCOUNT],
        format!("the picker offers the one other account: {choosable:?}"),
    );
    for name in &choosable {
        log.check(
            popup.contains(name),
            format!("the popup lists the alternate {name}"),
        );
    }
}

// ---------------------------------------------------------------------------
// The WebUI against a real hub (M12c, issues/2026-11-14-webui-e2e-cannot-prove-
// an-account-pinned-launch-reaches-the-replayed-provider.org)
// ---------------------------------------------------------------------------

/// How long the WebUI sidecar may take to answer its first page (vinxi builds
/// the client on start).
const WEBUI_READY_DEADLINE: Duration = Duration::from_secs(240);
/// How long the browser child may run before the launcher stops it.
const BROWSER_DEADLINE: Duration = Duration::from_secs(600);
/// The web app's sidecar, run from the repository root with the workspace's
/// own `yarn` (the same command `webui/e2e-tests/start-servers.sh` runs).
const WEBUI_SIDECAR_WORKSPACE: &str = "ah-webui-ssr-sidecar";

/// A process started in its own process group, killed with the group when it
/// is dropped: the WebUI sidecar is `yarn`, which runs `vinxi`, and the group
/// holds every child they start.
struct GroupedChild {
    child: Child,
}

impl GroupedChild {
    fn spawn(command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt as _;
        let child = command
            .process_group(0)
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn a grouped child");
        Self { child }
    }

    /// SIGKILL to the whole group, then reap the leader.
    fn kill_group(&mut self) {
        let Ok(pid) = libc::pid_t::try_from(self.child.id()) else {
            return;
        };
        // SAFETY: `killpg` only signals the process group this test created
        // with `process_group(0)`, whose id is the leader's pid. A group that
        // already ended answers ESRCH, which is ignored.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

impl Drop for GroupedChild {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// The WebUI's SSR sidecar, started against the hub's REST address
/// (`API_SERVER_URL`), serving on `port`.
fn start_webui_sidecar(repo_root: &Path, hub_url: &str, port: u16, work: &Path) -> GroupedChild {
    let stdout = std::fs::File::create(work.join("webui-sidecar.stdout")).expect("stdout");
    let stderr = std::fs::File::create(work.join("webui-sidecar.stderr")).expect("stderr");
    GroupedChild::spawn(
        Command::new("yarn")
            .args(["workspace", WEBUI_SIDECAR_WORKSPACE, "run", "dev"])
            .current_dir(repo_root)
            .env("PORT", port.to_string())
            .env("QUIET_MODE", "true")
            .env("API_SERVER_URL", hub_url)
            .stdout(stdout)
            .stderr(stderr),
    )
}

/// Wait until the sidecar answers its page, or fail with its log's location.
async fn wait_for_webui(base: &str, work: &Path, log: &mut TestLog) {
    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let deadline = tokio::time::Instant::now() + WEBUI_READY_DEADLINE;
    loop {
        if let Ok(response) = client.get(format!("{base}/")).send().await {
            if response.status().is_success() || response.status().is_redirection() {
                log.line(format!("webui ready at {base}"));
                return;
            }
        }
        log.check(
            tokio::time::Instant::now() < deadline,
            format!(
                "the WebUI answers at {base} (sidecar log: {})",
                work.join("webui-sidecar.stderr").display()
            ),
        );
        sleep(Duration::from_millis(500)).await;
    }
}

/// A temporary directory removed when its test passes, and kept when the test
/// panics, so the logs a failed run wrote can be read afterwards.
struct KeepOnPanic {
    dir: Option<tempfile::TempDir>,
}

impl KeepOnPanic {
    fn new(dir: tempfile::TempDir) -> Self {
        Self { dir: Some(dir) }
    }
}

impl std::ops::Deref for KeepOnPanic {
    type Target = tempfile::TempDir;

    fn deref(&self) -> &tempfile::TempDir {
        self.dir.as_ref().expect("the directory is held until drop")
    }
}

impl Drop for KeepOnPanic {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            if std::thread::panicking() {
                let path = dir.keep();
                eprintln!("kept the failed run's directory: {}", path.display());
            }
        }
    }
}

/// The free loopback port the sidecar is told to serve on.
fn free_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    listener.local_addr().expect("local address").port()
}

/// What one browser run is given: the WebUI's base URL, its one-time login code,
/// the session the page opens, the governed session the refusal step opens, and
/// the step the spec runs.
struct BrowserRun<'a> {
    base: &'a str,
    login_code: &'a str,
    session: &'a str,
    refused_session: &'a str,
    step: &'a str,
}

/// Run the browser child (`status-row-parity-account-switch.real-hub.spec.ts`)
/// against the stack's URLs, and wait for it, killing it after
/// [`BROWSER_DEADLINE`]. Its environment carries the one-time login code and the
/// result file; the code is never logged.
async fn run_browser_child(
    webui_dir: &Path,
    run: &BrowserRun<'_>,
    result_file: &Path,
    log: &mut TestLog,
) {
    let mut child = GroupedChild::spawn(
        Command::new("node")
            .args([
                "../../node_modules/playwright/cli.js",
                "test",
                "--config=playwright.config.ts",
                "tests/status-row-parity-account-switch.real-hub.spec.ts",
            ])
            .current_dir(webui_dir)
            .env("BASE_URL", run.base)
            .env("REAL_HUB_LOGIN_CODE", run.login_code)
            .env("REAL_HUB_SESSION_ID", run.session)
            .env("REAL_HUB_REFUSED_SESSION_ID", run.refused_session)
            .env("REAL_HUB_STEP", run.step)
            .env("REAL_HUB_RESULT_FILE", result_file)
            .stdout(std::fs::File::create(result_file.with_extension("stdout")).expect("stdout"))
            .stderr(std::fs::File::create(result_file.with_extension("stderr")).expect("stderr")),
    );
    let deadline = tokio::time::Instant::now() + BROWSER_DEADLINE;
    let status = loop {
        if let Some(status) = child.child.try_wait().expect("poll the browser child") {
            break status;
        }
        if tokio::time::Instant::now() >= deadline {
            child.kill_group();
            log.check(false, "the browser child finished before its deadline");
            unreachable!();
        }
        sleep(Duration::from_millis(250)).await;
    };
    log.check(
        status.success(),
        format!(
            "the browser child exits successfully ({status}; its output: {}, {})",
            result_file.with_extension("stdout").display(),
            result_file.with_extension("stderr").display()
        ),
    );
}

/// The WebUI's account switch, driven in a real browser against a real hub, a
/// real remote proxy with two enrolled accounts and a replay provider. Run by
/// name: `just webui-account-switch-real-hub`.
///
/// The hub is the in-process REST server (`Server`); the proxy is the real
/// `llm-api-proxy serve-remote`; the provider is the replay provider; the
/// WebUI is the real SSR sidecar, which serves the page and forwards its data
/// requests to the hub. The browser child
/// (`status-row-parity-account-switch.real-hub.spec.ts`) signs in with a
/// one-time login code minted by the hub, confirms a switch to a named account
/// and then to the balanced choice, and writes the hub's answers to a result
/// file. This test then asserts on the credential the replay provider saw on
/// the session's next request after each confirmed switch.
///
/// Not covered here: the launch of an agent through `ah agent start` (the
/// session is opened on the proxy as the device's agent would open it), and the
/// `no_alternate` refusal, which the Rust suite covers in
/// `e2e_remote_proxy_account_switch_refuses_pinned_and_unpermitted`.
///
/// Vacuity guards: the two accounts' credentials differ, and the first request
/// before any switch carries the default account's credential.
// The body's future is large (the stack of the hub, the proxy, the sidecar and
// the browser child's helpers all live in it), so it runs on the same
// large-stack runtime as the other tests that drive a whole stack
// (`daemon_rest.rs`): the default 2 MiB test thread overflows its stack.
#[test]
#[ignore = "runs a browser and the WebUI sidecar: run by name with just webui-account-switch-real-hub"]
fn webui_account_switch_real_hub() {
    ah_cli::on_ah_main_stack(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(webui_account_switch_real_hub_body())
    });
}

async fn webui_account_switch_real_hub_body() {
    let test = "webui_account_switch_real_hub";
    let mut log = TestLog::new(test);
    // Kept on failure: the sidecar's and the browser child's output live here,
    // and a panic would otherwise remove them.
    let work = KeepOnPanic::new(tempfile::tempdir().expect("work"));
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let repo_root = repo_root.canonicalize().expect("repository root");
    let webui_dir = repo_root.join("webui/e2e-tests");

    // The hub, the replay provider and the real proxy with two enrolled accounts.
    let server = Server::start_with_scopes(&[ah_local_db::LLM_USAGE_WRITE_SCOPE]).await;
    let mut provider = Provider::start_with(work.path(), Some(replay_for(SWITCH_TURNS))).await;
    let proxy = Proxy::start(&server, &provider, work.path(), &mut log).await;
    log.check(
        HOST_CLAUDE_KEY != HOST_TEAM_KEY,
        "the two enrolled accounts have different credentials",
    );

    // The session the page shows: opened on the proxy by its device, as the
    // launch of the agent opens it, and known to the hub.
    let token = server.issue_for(&uuid::Uuid::new_v4().simple().to_string()).await;
    // The hub creates the session the page opens (`/tasks/{id}` reads it), and
    // the proxy opens the same id as the session's capture.
    let session = server.harness.create_session().await;
    let (status, opened) = open_session_with(
        &proxy,
        &token,
        json!({"ah_session_id": session, "agent": "claude"}),
    )
    .await;
    log.check(
        status == 201 && opened["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the session opens on the default account: {status} {opened}"),
    );
    let capture = opened["capture_session_id"].as_str().expect("capture id").to_string();
    log.check(
        request_turn(&proxy, &capture, &token, "sw-1").await == 200
            && key_of_turn(&mut provider, "sw-1") == [HOST_CLAUDE_KEY],
        "the first request carries the default account's credential",
    );

    // The fleet's burn of the two accounts, as the switch tests seed it: the
    // hub's runway and the scored selection read it.
    let base = chrono::Utc::now().timestamp_millis();
    seed_fleet_burn(
        &server,
        "dev-a",
        "claude:host-claude",
        base,
        &[(20.0, 20), (40.0, 0)],
    )
    .await;
    seed_fleet_burn(&server, "dev-b", "claude:host-claude", base, &[(30.0, 10)]).await;
    seed_fleet_burn(
        &server,
        "dev-a",
        "claude:host-claude-team",
        base,
        &[(10.0, 20), (15.0, 10), (20.0, 0)],
    )
    .await;

    // The governed session: its policy permits only the default account, so a
    // balanced switch has no permitted alternate and the proxy refuses it.
    let refused_session = server.harness.create_session().await;
    let (status, governed) = open_session_with(
        &proxy,
        &token,
        json!({
            "ah_session_id": refused_session, "agent": "claude",
            "llm_policy": {"repositories": [
                {"id": "governed-repo", "account_sets": [[HOST_CLAUDE_ACCOUNT]]}
            ]}
        }),
    )
    .await;
    log.check(
        status == 201 && governed["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the governed session opens on the permitted account: {status} {governed}"),
    );
    let refused_capture = governed["capture_session_id"].as_str().expect("id").to_string();
    // The page shows the session's account from its usage, so the session sends
    // one request first (its turn is not one the checks below read).
    log.check(
        request_turn(&proxy, &refused_capture, &token, "sw-5").await == 200
            && key_of_turn(&mut provider, "sw-5") == [HOST_CLAUDE_KEY],
        "the governed session's first request carries its account's credential",
    );

    // The WebUI, served by the real sidecar against this hub.
    let port = free_loopback_port();
    // `localhost`, not `127.0.0.1`: vinxi's dev server listens on the IPv6
    // loopback (`[::1]`) only, so the IPv4 literal refuses every connection.
    let base_url = format!("http://localhost:{port}");
    let _sidecar = start_webui_sidecar(&repo_root, &server.url(), port, work.path());
    wait_for_webui(&base_url, work.path(), &mut log).await;

    // The browser's two confirmed switches, one run each. A run confirms one
    // switch; the launcher then checks the replay provider on the session's
    // next request, and the next run starts from the account that switch left
    // the session on. Each run has its own one-time login code, minted by the
    // hub in-process and never written to the log.
    let steps = [
        (
            "target",
            json!({"target_account": HOST_TEAM_ACCOUNT}),
            HOST_TEAM_ACCOUNT,
            "sw-2",
            HOST_TEAM_KEY,
        ),
        (
            "balanced",
            json!({"strategy": "balanced"}),
            HOST_CLAUDE_ACCOUNT,
            "sw-3",
            HOST_CLAUDE_KEY,
        ),
    ];
    for (step, request, account, turn, key) in steps {
        let login_code = server
            .harness
            .ui_auth
            .mint(ah_rest_server::data_auth::UiCredentialKind::LoginCode)
            .expect("mint a WebUI login code");
        let result_file = work.path().join(format!("browser-{step}.json"));
        let run = BrowserRun {
            base: &base_url,
            login_code: &login_code,
            session: &session,
            refused_session: &refused_session,
            step,
        };
        run_browser_child(&webui_dir, &run, &result_file, &mut log).await;

        // What the hub answered to the confirmed switch.
        let records: Vec<Value> = serde_json::from_str(
            &std::fs::read_to_string(&result_file).expect("the browser child's result file"),
        )
        .expect("the result file is JSON");
        log.check(
            records.len() == 1
                && records[0]["status"] == 200
                && records[0]["request"] == request
                && records[0]["answer"]["account"] == account,
            format!("the {step} switch was sent and answered for {account}: {records:?}"),
        );

        // After Confirm: the session's next request carries the account the
        // hub answered, as the replay provider records it.
        log.check(
            request_turn(&proxy, &capture, &token, turn).await == 200
                && key_of_turn(&mut provider, turn) == [key],
            format!("after the {step} switch the replay provider sees {account}'s credential"),
        );
    }
    log.check(
        bound_account(&proxy, &capture) == HOST_CLAUDE_ACCOUNT,
        "the proxy records the session on the scored account",
    );

    // The refused switch: the page confirms the balanced choice on the governed
    // session, and the proxy answers no_alternate.
    let login_code = server
        .harness
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::LoginCode)
        .expect("mint a WebUI login code");
    let refused_result = work.path().join("browser-refused.json");
    let run = BrowserRun {
        base: &base_url,
        login_code: &login_code,
        session: &session,
        refused_session: &refused_session,
        step: "refused",
    };
    run_browser_child(&webui_dir, &run, &refused_result, &mut log).await;
    let refused: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(&refused_result).expect("the browser child's result file"),
    )
    .expect("the result file is JSON");
    log.check(
        refused.len() == 1
            && refused[0]["status"] == 409
            && refused[0]["answer"]["reason"] == "no_alternate",
        format!("the proxy refuses the balanced switch with no_alternate: {refused:?}"),
    );
    log.check(
        request_turn(&proxy, &refused_capture, &token, "sw-4").await == 200
            && key_of_turn(&mut provider, "sw-4") == [HOST_CLAUDE_KEY]
            && bound_account(&proxy, &refused_capture) == HOST_CLAUDE_ACCOUNT,
        "after the refused switch the replay provider still sees the session's credential",
    );
    log.line("webui_account_switch_real_hub: passed");
}

// ---------------------------------------------------------------------------
// The seeded start in fleet mode (FM20 Follow-ups 1)
// ---------------------------------------------------------------------------

/// The fixed text of the seed's hand-off turn in [`seed_script`].
const SEED_HANDOFF: &str = "SEEDED-HANDOFF";
/// What the test writes into the seeded file just before the launch; an
/// earlier version of the file says [`SEED_STALE`].
const SEED_FRESH: &str = "SEED-BYTES-FRESH";
const SEED_STALE: &str = "SEED-BYTES-STALE";
/// The fork's question, the first turn of the Manager's that the fleet proxy
/// forwards.
const SEED_FORK_QUESTION: &str = "SEED-FORK-QUESTION: what does the journal say?";

/// One step reading `file`, then the hand-off.
/// Built from the format's own types, so a change to the format breaks this
/// test as it breaks the launcher's.
fn seed_script(file: &Path) -> ah_domain_types::manager_seed::SeedScript {
    use ah_domain_types::manager_seed::{
        SEED_AGENT_CLAUDE, SEED_SCRIPT_VERSION, SeedCall, SeedHandoff, SeedScript, SeedStep,
    };
    SeedScript {
        version: SEED_SCRIPT_VERSION,
        agent: SEED_AGENT_CLAUDE.to_string(),
        steps: vec![SeedStep {
            text: Some("Reading the journal.".to_string()),
            calls: vec![SeedCall {
                name: "Read".to_string(),
                input: json!({"file_path": file}),
            }],
        }],
        handoff: SeedHandoff {
            text: SEED_HANDOFF.to_string(),
        },
        watches: Vec::new(),
    }
    .validated()
    .expect("a valid seed script")
}

/// The real Claude Code on `PATH`, or why there is none.
fn real_claude_on_path() -> Result<PathBuf, String> {
    let found = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("claude"))
                .find(|candidate| candidate.is_file())
        })
        .ok_or("no `claude` on PATH")?;
    std::fs::canonicalize(&found).map_err(|error| format!("resolve {}: {error}", found.display()))
}

/// What one `ah claude --manager-feed` launch did.
struct SeedRun {
    status: std::process::ExitStatus,
    /// Claude Code's `result` text, when it printed one.
    reply: Option<String>,
}

/// Run `ah claude … --manager-feed <spec> <prompt> -- <Claude Code args>` on
/// `device` with the real Claude Code `claude`, as the Manager host launches
/// one turn of the baseline `conversation` (`ManagerFeedLaunch`'s spec and
/// arguments, as the local seed e2e in `manager_fork.rs` does). The baseline's
/// spec carries `seed`. In remote mode the spec travels in the capture-session
/// request, and the fleet proxy runs the feed stage.
async fn seed_launch(
    device: &mut Device,
    claude: &Path,
    conversation: &str,
    seed: Option<&ah_domain_types::manager_seed::SeedScript>,
    kind: ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind,
    prompt: &str,
    log: &mut TestLog,
) -> SeedRun {
    use ah_domain_types::manager_feed::ManagerFeedRole;
    use ah_domain_types::manager_feed_launch::ManagerFeedLaunch;
    device.launches += 1;
    let run = device.launches;
    let launch = ManagerFeedLaunch {
        conversation: conversation.to_string(),
        launch: kind,
        // A path on the device, which the fleet proxy ignores.
        state_dir: device.dir.path().join("feed-state"),
        fork_conversation: None,
        launch_config: None,
    };
    let mut spec = launch.to_feed_spec().expect("a feed spec");
    if spec.role == ManagerFeedRole::Baseline {
        spec.seed = seed.cloned();
    }
    let cli_args = launch
        .cli_args(|conversation| -> Result<Vec<String>, String> {
            ah_recovery_capability::registry()
                .native_resume(ah_domain_types::AgentSoftware::Claude)
                .map_err(|refusal| format!("Claude Code's native resume: {refusal:?}"))?
                .passthrough_args(conversation)
                .map_err(|error| format!("Claude Code's resume of the baseline: {error:?}"))
        })
        .expect("the launch's Claude Code arguments");
    let mut command = device_ah(device);
    command
        .args([
            "claude",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&device.work)
        // The baseline's transcript must be where its forks and resumes look.
        .args(["--home-isolation", "host", "--output-format", "json"])
        .arg("--manager-feed")
        .arg(serde_json::to_string(&spec).expect("spec JSON"))
        .arg(prompt)
        .args(&cli_args)
        .env("AH_CLAUDE_BINARY", claude)
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy"),
        )
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &device.relay_out)
        // The operator exported a key of their own; remote mode removes it.
        .env("ANTHROPIC_API_KEY", OPERATOR_KEY)
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        // Claude Code's other traffic reaches no real network.
        .env(
            llm_api_proxy::remote::relay::REFUSE_LOCAL_TUNNELS_TEST_ENV,
            "1",
        )
        .env("AH_LOG_LEVEL", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn ah claude");
    let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ah claude did not finish (log {})", log.path.display()))
        .expect("wait for ah");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let reply = stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .and_then(|result| result.get("result").and_then(Value::as_str).map(str::to_string));
    log.line(format!(
        "seed launch {run} ({}): {}\nstdout:\n{stdout}\nstderr:\n{}",
        kind.as_str(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    SeedRun {
        status: output.status,
        reply,
    }
}

/// The fleet proxy's ledger records of `kind` for the baseline
/// `conversation`, from every capture session's directory.
fn fleet_ledger(proxy: &Proxy, conversation: &str, kind: &str) -> Vec<Value> {
    let mut records = Vec::new();
    let Ok(sessions) = std::fs::read_dir(proxy.state_dir.join("capture-sessions")) else {
        return records;
    };
    for session in sessions.flatten() {
        let ledger = session.path().join("synthesized-turns.jsonl");
        let text = std::fs::read_to_string(&ledger).unwrap_or_default();
        records.extend(
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|record| record["kind"] == kind && record["conversation"] == conversation),
        );
    }
    records
}

/// The `tool_result` content Claude Code recorded in conversation
/// `conversation`'s transcript (under `home`) for the call `id`.
fn transcript_tool_result(home: &Path, conversation: &str, id: &str) -> Option<String> {
    let name = format!("{conversation}.jsonl");
    files_under(&[&home.join(".claude").join("projects")])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|file| file == name.as_str()))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .collect::<Vec<_>>()
        })
        .flat_map(|record| {
            record
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .map(|block| match &block["content"] {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
}

/// The Messages requests the provider has received so far.
fn messages_requests(provider: &mut Provider) -> Vec<String> {
    provider
        .seen()
        .iter()
        .filter(|seen| seen.head.starts_with("POST /v1/messages"))
        .map(|seen| seen.body.clone())
        .collect()
}

/// FM20 Follow-ups 1, the seeded start (`FM-AREQ36`) in fleet mode: the real
/// Claude Code, started by `ah claude … --manager-feed <spec>` on a device
/// configured for the fleet proxy, so the spec, with its seed script, travels
/// in the capture-session request and the fleet proxy plays the seed
/// (`specs/Active-Proxy.md` § Journal-feed turns, "The seed script"). The
/// script's one step reads a file the test rewrote just before the launch.
/// It checks:
///
/// - **seeded**: the fleet proxy answered S with the step, then the
///   hand-off (`manager_seed_turn`, `manager_seed_handoff` in the capture
///   session's ledger), Claude Code ended its turn on the hand-off text, and
///   no Messages request of S reached the provider;
/// - **current bytes**: S's transcript holds the Read's result as written
///   just before the launch, not its earlier version;
/// - **forks are forwarded**: a fork of S sends its first turn to the
///   provider, carrying the seeded history (the fresh bytes and the
///   hand-off). The simulated provider's answer is not a Messages response,
///   so the fork's turn itself fails; what is asserted is the request.
///
/// The negative control: a seed whose Read names a missing file records
/// `manager_seed_failed`, and S's next turn is refused: no further ledger
/// record, nothing reaches the provider.
///
/// # Mocks
///
/// The simulated provider only; `ah`, the device relay, the fleet proxy, the
/// server and Claude Code are the real binaries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_fleet_proxy_plays_the_seed_for_the_real_claude_code() {
    use ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind as Kind;
    use ah_domain_types::manager_seed::{SEED_START_PROMPT, seed_tool_use_id};
    let test = "e2e_fleet_proxy_plays_the_seed_for_the_real_claude_code";
    let mut log = TestLog::new(test);
    let claude = match real_claude_on_path() {
        Ok(claude) => claude,
        Err(reason) => return guest_unavailable(&mut log, test, REQUIRE_REAL_AGENTS_ENV, &reason),
    };
    log.line(format!("claude {}", claude.display()));
    let (_work, _server, mut provider, proxy, mut device) = topology(&mut log).await;
    let journal = device.work.join("journal.org");
    std::fs::write(&journal, format!("* Journal\n{SEED_STALE}\n")).expect("journal");
    let seed = seed_script(&journal);
    let conversation = uuid::Uuid::new_v4().to_string();

    // The file changes just before the launch.
    std::fs::write(&journal, format!("* Journal\n{SEED_FRESH}\n")).expect("journal");
    let start = seed_launch(
        &mut device,
        &claude,
        &conversation,
        Some(&seed),
        Kind::Start,
        SEED_START_PROMPT,
        &mut log,
    )
    .await;
    log.check(
        start.status.success() && start.reply.as_deref() == Some(SEED_HANDOFF),
        format!(
            "S ended on the hand-off: {} {:?}",
            start.status, start.reply
        ),
    );
    let steps = fleet_ledger(&proxy, &conversation, "manager_seed_turn");
    let handoffs = fleet_ledger(&proxy, &conversation, "manager_seed_handoff");
    log.check(
        steps.len() == 1 && steps[0]["step"] == 1 && handoffs.len() == 1,
        format!("the capture session's ledger holds steps {steps:?} and hand-offs {handoffs:?}"),
    );
    log.check(
        fleet_ledger(&proxy, &conversation, "manager_seed_failed").is_empty(),
        "the seed did not fail",
    );
    let reached = messages_requests(&mut provider);
    log.check(
        reached.is_empty(),
        format!(
            "no Messages request of S reached the provider: {}",
            reached.len()
        ),
    );
    let read = transcript_tool_result(&device.home, &conversation, &seed_tool_use_id(0, 0));
    log.check(
        read.as_deref()
            .is_some_and(|read| read.contains(SEED_FRESH) && !read.contains(SEED_STALE)),
        format!("the seeded Read holds the bytes written just before the launch: {read:?}"),
    );

    // A fork's first turn goes to the provider, carrying the seeded history.
    let _fork = seed_launch(
        &mut device,
        &claude,
        &conversation,
        None,
        Kind::Fork,
        SEED_FORK_QUESTION,
        &mut log,
    )
    .await;
    let forwarded = messages_requests(&mut provider);
    log.check(
        !forwarded.is_empty() && forwarded.iter().all(|body| body.contains(SEED_FORK_QUESTION)),
        format!(
            "only the fork's turn reached the provider: {} requests",
            forwarded.len()
        ),
    );
    log.check(
        forwarded
            .first()
            .is_some_and(|body| body.contains(SEED_FRESH) && body.contains(SEED_HANDOFF)),
        "the fork's first request carries the seeded Read and the hand-off",
    );

    // The negative control: a seed that cannot read its file fails.
    let failing = uuid::Uuid::new_v4().to_string();
    let missing = seed_script(&device.work.join("missing.org"));
    let failed = seed_launch(
        &mut device,
        &claude,
        &failing,
        Some(&missing),
        Kind::Start,
        SEED_START_PROMPT,
        &mut log,
    )
    .await;
    let records = fleet_ledger(&proxy, &failing, "manager_seed_failed");
    log.check(
        records.len() == 1
            && records[0]["reason"] == "tool_error"
            && records[0]["tool"] == "Read"
            && fleet_ledger(&proxy, &failing, "manager_seed_handoff").is_empty(),
        format!("the failing seed recorded {records:?}"),
    );
    log.check(
        failed
            .reply
            .as_deref()
            .is_some_and(|reply| reply.contains("seed failed at step 1")),
        format!(
            "the failing S ended on the failure text: {:?}",
            failed.reply
        ),
    );
    let before = messages_requests(&mut provider).len();
    // The start's side requests (no tools) got the fixed reply, recorded as
    // feed turns; the refused resume must add none.
    let answered = |kind: &str| fleet_ledger(&proxy, &failing, kind).len();
    let (fed_before, seeded_before) =
        (answered("manager_feed_turn"), answered("manager_seed_turn"));
    let next = seed_launch(
        &mut device,
        &claude,
        &failing,
        None,
        Kind::Resume,
        "MANAGER-JOURNAL-ENTRY 01",
        &mut log,
    )
    .await;
    log.check(
        !next.status.success()
            && answered("manager_feed_turn") == fed_before
            && answered("manager_seed_turn") == seeded_before,
        format!(
            "a failed seed's next turn was refused, not answered: {}",
            next.status
        ),
    );
    log.check(
        messages_requests(&mut provider).len() == before,
        "a failed seed's next turn did not reach the provider",
    );
}
