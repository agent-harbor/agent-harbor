// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the `serve-remote` integration tests
//! (`tests/serve_remote.rs`, `tests/remote_injection.rs`): the per-test log,
//! the loopback provider simulator and decoy, the proxy process, and TLS /
//! HTTP clients. Each test file that uses it states its mocks in its own
//! header; the justifications are repeated on the items below.

// Each test binary uses a different subset of the fixtures.
#![allow(dead_code)]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
pub use std::net::SocketAddr;
pub use std::path::{Path, PathBuf};
pub use std::process::{Child, Command, Stdio};
pub use std::sync::Arc;
pub use std::sync::atomic::{AtomicUsize, Ordering};

pub use llm_api_proxy::mitm::{generate_ca, issue_server_certificate};
pub use llm_api_proxy::remote::DeviceToken;
pub use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub use tokio::net::{TcpListener, TcpStream};
pub use tokio::sync::mpsc;
pub use tokio::time::{Duration, sleep, timeout};
pub use tokio_rustls::rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
pub use tokio_rustls::{TlsAcceptor, TlsConnector};

pub const PROVIDER_HOST: &str = "api.anthropic.com";
pub const PUBLIC_NAME: &str = "localhost";
pub const VALID_TOKEN: &str = "ahpx_test_valid_device_token_0001";
pub const UNKNOWN_TOKEN: &str = "ahpx_test_unknown_device_token_0002";
pub const DEVICE_ID: &str = "test-device-1";
pub const PROVIDER_BODY: &str = r#"{"ok":true,"source":"simulated-provider"}"#;
pub const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// The fake key of the proxy host's default Claude account in every setup.
pub const HOST_CLAUDE_KEY: &str = "sk-ant-api03-fake-proxy-host-claude-key";
/// The fake key of the proxy host's default Codex account in every setup.
pub const HOST_CODEX_KEY: &str = "sk-fake-proxy-host-codex-key";
/// Names of those default accounts.
pub const HOST_CLAUDE_ACCOUNT: &str = "host-claude";
pub const HOST_CODEX_ACCOUNT: &str = "host-codex";

/// Proxy variables a spawned `serve-remote` must not inherit. Its outbound
/// client honours them, so an ambient proxy in the developer's or CI's shell
/// would carry the simulated provider traffic out of the test's own routing.
const AMBIENT_PROXY_ENV: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Remove every [`AMBIENT_PROXY_ENV`] variable from a child's environment, so
/// the child's routing depends only on what the test configures.
fn drop_ambient_proxy_env(command: &mut Command) {
    for name in AMBIENT_PROXY_ENV {
        command.env_remove(name);
    }
}

/// The `llm-api-proxy` binary: Cargo names it to this crate's own tests;
/// another crate's tests that include these fixtures (`ah-cli`'s custody
/// tests) find it in the same target directory as their own executable.
pub fn proxy_binary() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_llm-api-proxy") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("the test executable");
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the test executable lives in <target>/<profile>/deps");
    let binary = profile_dir.join(format!("llm-api-proxy{}", std::env::consts::EXE_SUFFIX));
    assert!(
        binary.is_file(),
        "{} is missing; build it first (`just build-rust-test-binaries`)",
        binary.display()
    );
    binary
}

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

/// Per-test log file (AGENTS.md: every test writes a unique log; failures
/// name the file instead of flooding the console).
pub struct TestLog {
    pub path: PathBuf,
    pub file: std::fs::File,
}

impl TestLog {
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-serve-remote-tests");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    #[track_caller]
    pub fn check(&mut self, condition: bool, message: impl AsRef<str>) {
        if condition {
            self.line(format!("ok: {}", message.as_ref()));
        } else {
            self.fail(message);
        }
    }

    #[track_caller]
    pub fn fail(&mut self, message: impl AsRef<str>) -> ! {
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
pub struct ObservedRequest {
    pub head: String,
    pub body: Vec<u8>,
}

impl ObservedRequest {
    pub fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    pub fn has_header(&self, name: &str) -> bool {
        !self.header_values(name).is_empty()
    }

    /// Every value of header `name` (case-insensitive), in order.
    pub fn header_values(&self, name: &str) -> Vec<String> {
        self.head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(header, _)| header.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
            .collect()
    }

    /// The request target (path and query) of the request line.
    pub fn target(&self) -> &str {
        self.request_line().split_whitespace().nth(1).unwrap_or("")
    }
}

/// Read one HTTP/1.1 request (head and `content-length` body).
pub async fn read_request<S>(stream: &mut S) -> Option<(String, Vec<u8>)>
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

/// A simulated provider's answer to one request.
#[derive(Debug, Clone)]
pub struct SimResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// The body's bytes as sent: a compressed body (with its
    /// `content-encoding` among `headers`) is sent as it is.
    pub body: Vec<u8>,
}

/// Whether a request's `Accept-Encoding` values offer `coding` (a list
/// member, ignoring quality values; RFC 9110 § 12.5.3).
pub fn offers_coding(accept_encoding: &[String], coding: &str) -> bool {
    accept_encoding
        .iter()
        .flat_map(|value| value.split(','))
        .any(|member| member.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(coding))
}

impl SimResponse {
    /// `200` with [`PROVIDER_BODY`].
    pub fn ok() -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: PROVIDER_BODY.into(),
        }
    }
}

/// Decides a simulated provider's answer from the request it received.
pub type Responder = Arc<dyn Fn(&ObservedRequest) -> SimResponse + Send + Sync>;

/// Loopback HTTPS provider simulator that counts accepted TCP connections.
pub struct ProviderSim {
    pub addr: SocketAddr,
    pub ca_path: PathBuf,
    pub scheme: &'static str,
    pub accepted: Arc<AtomicUsize>,
    pub requests: mpsc::UnboundedReceiver<ObservedRequest>,
    pub task: tokio::task::JoinHandle<()>,
}

impl Drop for ProviderSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ProviderSim {
    /// An HTTPS simulator (throwaway CA, `localhost` leaf).
    pub async fn start(dir: &Path) -> Self {
        Self::start_with(dir, Arc::new(|_: &ObservedRequest| SimResponse::ok())).await
    }

    /// An HTTPS simulator whose answers `responder` decides (a WebSocket
    /// upgrade is still answered `101`).
    pub async fn start_with(dir: &Path, responder: Responder) -> Self {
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
        Self::spawn(
            Some(TlsAcceptor::from(Arc::new(tls))),
            ca_path,
            "https",
            responder,
        )
        .await
    }

    /// A plaintext simulator. The MITM's WebSocket upstream client trusts
    /// only the public web PKI (not `--upstream-ca-cert`), so a test of the
    /// WebSocket forwarding site routes its host to a plaintext `ws://`
    /// simulator instead.
    pub async fn start_plaintext(dir: &Path) -> Self {
        Self::spawn(
            None,
            dir.join("no-provider-ca.pem"),
            "http",
            Arc::new(|_: &ObservedRequest| SimResponse::ok()),
        )
        .await
    }

    async fn spawn(
        acceptor: Option<TlsAcceptor>,
        ca_path: PathBuf,
        scheme: &'static str,
        responder: Responder,
    ) -> Self {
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
                let responder = responder.clone();
                tokio::spawn(async move {
                    match acceptor {
                        Some(acceptor) => {
                            if let Ok(stream) = acceptor.accept(stream).await {
                                Self::serve_one(stream, tx, responder).await;
                            }
                        }
                        None => Self::serve_one(stream, tx, responder).await,
                    }
                });
            }
        });
        Self {
            addr,
            ca_path,
            scheme,
            accepted,
            requests,
            task,
        }
    }

    /// Record one request and answer it: `200` with [`PROVIDER_BODY`], or,
    /// for a WebSocket upgrade, `101` (RFC 6455 §4.2.2) followed by a close
    /// (the tests only inspect what the upgrade carried).
    async fn serve_one<S>(
        mut stream: S,
        tx: mpsc::UnboundedSender<ObservedRequest>,
        responder: Responder,
    ) where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Some((head, body)) = read_request(&mut stream).await else {
            return;
        };
        let websocket_key = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("sec-websocket-key"))
            .map(|(_, value)| value.trim().to_string());
        let observed = ObservedRequest { head, body };
        let answer = responder(&observed);
        let _ = tx.send(observed);
        if let Some(key) = websocket_key {
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
            // A WebSocket close frame (opcode 8, empty payload, unmasked as a
            // server frame must be), then the end of the connection.
            let _ = stream.write_all(&[0x88, 0x00]).await;
            let _ = stream.flush().await;
            sleep(Duration::from_millis(100)).await;
            let _ = stream.shutdown().await;
            return;
        }
        let reason = match answer.status {
            200 => "OK",
            401 => "Unauthorized",
            403 => "Forbidden",
            429 => "Too Many Requests",
            _ => "Status",
        };
        let headers: String = answer
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        let mut response = format!(
            "HTTP/1.1 {} {reason}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
            answer.status,
            answer.body.len(),
        )
        .into_bytes();
        response.extend_from_slice(&answer.body);
        let _ = stream.write_all(&response).await;
        let _ = stream.shutdown().await;
    }

    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    pub fn route_arg(&self) -> String {
        self.route_arg_for(PROVIDER_HOST)
    }

    /// A `--route` sending `host` to this simulator.
    pub fn route_arg_for(&self, host: &str) -> String {
        format!("{host}={}://localhost:{}", self.scheme, self.addr.port())
    }

    /// Every request received so far, without waiting.
    pub fn drain(&mut self) -> Vec<ObservedRequest> {
        let mut drained = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            drained.push(request);
        }
        drained
    }

    pub async fn next_request(&mut self, log: &mut TestLog) -> ObservedRequest {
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
pub struct Decoy {
    pub addr: SocketAddr,
    pub accepted: Arc<AtomicUsize>,
    pub task: tokio::task::JoinHandle<()>,
}

impl Drop for Decoy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Decoy {
    pub async fn start() -> Self {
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

    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// The proxy process
// ---------------------------------------------------------------------------

/// Everything a test needs to (re)start a proxy on one state directory.
///
/// The proxy host's credential registry is a temporary `ah-credentials`
/// registry (`--credentials-dir`) holding fake keys only; its default
/// accounts come from a configuration file (`--credentials-config`).
pub struct ProxySetup {
    pub work: PathBuf,
    pub state_dir: PathBuf,
    pub tokens_file: PathBuf,
    pub routes: Vec<String>,
    pub upstream_ca: Option<PathBuf>,
    pub credentials_dir: PathBuf,
    pub credentials_config: PathBuf,
    pub default_accounts: Vec<(String, String)>,
    /// Further `serve-remote` options (e.g. capture-session bounds).
    pub extra_args: Vec<String>,
    /// Verifier options replacing `--device-tokens <tokens_file>` (for
    /// example `--token-verifier server:<URL> --server-service-token-file
    /// <FILE>`).
    pub token_verifier_args: Option<Vec<String>>,
    /// Further configuration-file text after `[credentials.default-accounts]`
    /// (for example `[credentials.selection]`).
    pub config_extra: String,
    /// `$CREDENTIALS_DIRECTORY` of the proxy, as a systemd unit that loads
    /// credentials would set it (decision Q62); `None` removes the variable,
    /// so a test never sees the credentials of a unit the test runner itself
    /// may run in.
    pub credentials_directory: Option<PathBuf>,
    /// Further environment variables of the proxy process (for example the
    /// account-health test clock, decision Q95).
    pub extra_env: Vec<(String, std::ffi::OsString)>,
}

impl ProxySetup {
    /// A setup with one device token ([`VALID_TOKEN`] for [`DEVICE_ID`]) and
    /// a registry holding a default Claude and a default Codex account.
    pub async fn new(work: &Path) -> Self {
        let mut setup = Self::bare(work);
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                HOST_CLAUDE_ACCOUNT,
                serde_json::json!({ "ANTHROPIC_API_KEY": HOST_CLAUDE_KEY }),
            )
            .await;
        setup
            .add_account(
                ah_credentials::AgentSoftware::Codex,
                HOST_CODEX_ACCOUNT,
                serde_json::json!({ "OPENAI_API_KEY": HOST_CODEX_KEY }),
            )
            .await;
        setup.set_default_account("claude", HOST_CLAUDE_ACCOUNT);
        setup.set_default_account("codex", HOST_CODEX_ACCOUNT);
        setup
    }

    /// A setup with one device token and an empty registry, no default
    /// account and no further configuration.
    pub fn bare(work: &Path) -> Self {
        let tokens_file = work.join("device-tokens");
        std::fs::write(
            &tokens_file,
            format!(
                "# throwaway test token\n{} {DEVICE_ID}\n",
                DeviceToken::new(VALID_TOKEN).sha256_hex()
            ),
        )
        .expect("write token file");
        let setup = Self {
            work: work.to_path_buf(),
            // Not created up front: serve-remote creates it.
            state_dir: work.join("state"),
            tokens_file,
            routes: Vec::new(),
            upstream_ca: None,
            credentials_dir: work.join("proxy-host-credentials"),
            credentials_config: work.join("proxy-host-config.toml"),
            default_accounts: Vec::new(),
            extra_args: Vec::new(),
            token_verifier_args: None,
            config_extra: String::new(),
            credentials_directory: None,
            extra_env: Vec::new(),
        };
        setup.write_config();
        setup
    }

    /// Replace the configuration text after the default accounts (for
    /// example `[credentials.selection]`) and rewrite the file the running
    /// proxy re-reads.
    pub fn set_config_extra(&mut self, text: &str) {
        self.config_extra = text.to_string();
        self.write_config();
    }

    fn write_config(&self) {
        let mut text = String::from("[credentials.default-accounts]\n");
        for (agent, account) in &self.default_accounts {
            text.push_str(&format!("{agent} = \"{account}\"\n"));
        }
        text.push_str(&self.config_extra);
        std::fs::write(&self.credentials_config, text).expect("write credentials config");
    }

    fn credentials_config(&self) -> ah_credentials::CredentialsConfig {
        ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_dir.clone()),
            ..Default::default()
        }
    }

    /// Add (or replace the payload of) an account in the proxy host's
    /// registry.
    pub async fn add_account(
        &self,
        agent: ah_credentials::AgentSoftware,
        name: &str,
        payload: serde_json::Value,
    ) {
        let config = self.credentials_config();
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        let account = match registry.find_account_by_name_and_agent(name, &agent).await {
            Some(account) => account,
            None => {
                let account = ah_credentials::Account::new(name.to_string(), agent);
                registry.add_account(account.clone()).await.expect("add account");
                registry.save().await.expect("save registry");
                account
            }
        };
        ah_credentials::storage::write_account_credentials(&config, &account, &payload, None, None)
            .await
            .expect("write account credentials");
    }

    /// Record `plan_tier` as the plan of `agent`'s account `name` in the proxy
    /// host's registry (its `telemetry.plan_tier`, as a verification records
    /// it). The account must exist.
    pub async fn set_plan_tier(
        &self,
        agent: ah_credentials::AgentSoftware,
        name: &str,
        plan_tier: &str,
    ) {
        let config = self.credentials_config();
        let mut registry =
            ah_credentials::storage::load_registry(&config).await.expect("load registry");
        let account = registry
            .accounts
            .iter_mut()
            .find(|account| account.agent == agent && account.name == name)
            .expect("the account is in the registry");
        account.telemetry.plan_tier = Some(plan_tier.to_string());
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .expect("save registry");
    }

    /// Remove an account from the proxy host's registry the way `ah
    /// credentials remove` does for an account the vault does not hold
    /// (`remove_account` in `crates/ah-cli/src/credentials/commands.rs`):
    /// the registry entry, saved, then its key files. The running proxy
    /// reads the registry again for every account it resolves.
    pub async fn remove_account(&self, agent: ah_credentials::AgentSoftware, name: &str) {
        let config = self.credentials_config();
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        registry
            .remove_account_by_name_and_agent(name, &agent)
            .await
            .expect("remove account")
            .expect("the account is in the registry");
        registry.save().await.expect("save registry");
        for encrypted in [true, false] {
            let path =
                ah_credentials::storage::credential_file_path(&config, name, &agent, encrypted)
                    .expect("credential path");
            let _ = std::fs::remove_file(path);
        }
    }

    /// Set an account's registry status (for example
    /// `AccountStatus::Inactive`), as the registry records it when the
    /// account is disabled, retired or its login expired, and save it.
    pub async fn set_account_status(
        &self,
        agent: ah_credentials::AgentSoftware,
        name: &str,
        status: ah_credentials::AccountStatus,
    ) {
        let registry = ah_credentials::AccountRegistry::new(self.credentials_config());
        registry.load().await.expect("load registry");
        let mut account = registry
            .remove_account_by_name_and_agent(name, &agent)
            .await
            .expect("take the account")
            .expect("the account is in the registry");
        account.status = status;
        registry.add_account(account).await.expect("put the account back");
        registry.save().await.expect("save registry");
    }

    /// Set (or replace) the proxy host's default account for `agent` and
    /// rewrite the configuration file the running proxy re-reads.
    pub fn set_default_account(&mut self, agent: &str, account: &str) {
        self.default_accounts.retain(|(existing, _)| existing != agent);
        self.default_accounts.push((agent.to_string(), account.to_string()));
        self.write_config();
    }

    /// Add another device token to the token file (before `start`).
    pub fn add_device_token(&self, token: &str, device_id: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.tokens_file)
            .expect("open token file");
        writeln!(file, "{} {device_id}", DeviceToken::new(token).sha256_hex())
            .expect("append token");
    }

    pub fn with_provider(mut self, provider: &ProviderSim) -> Self {
        self.routes.push(provider.route_arg());
        self.upstream_ca = Some(provider.ca_path.clone());
        self
    }

    pub fn ca_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca.pem")).expect("read ca.pem")
    }

    pub fn key_pem(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("ca-key.pem")).expect("read ca-key.pem")
    }

    /// The `serve-remote` command of this setup, without its output files.
    fn serve_command(&self) -> Command {
        let mut command = Command::new(proxy_binary());
        command
            .arg("serve-remote")
            // The key stays in ca-key.pem (debug builds only): a test never
            // touches the login Keychain or the Secret Service (RLP-AREQ3).
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["--listen", "127.0.0.1:0"])
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME]);
        drop_ambient_proxy_env(&mut command);
        match &self.token_verifier_args {
            Some(args) => {
                command.args(args);
            }
            None => {
                command.arg("--device-tokens").arg(&self.tokens_file);
            }
        }
        command
            .arg("--credentials-config")
            .arg(&self.credentials_config)
            .arg("--credentials-dir")
            .arg(&self.credentials_dir);
        for route in &self.routes {
            command.args(["--route", route]);
        }
        if let Some(ca) = &self.upstream_ca {
            command.arg("--upstream-ca-cert").arg(ca);
        }
        command.args(&self.extra_args);
        command.envs(self.extra_env.iter().map(|(name, value)| (name, value)));
        match &self.credentials_directory {
            Some(dir) => {
                command.env(ah_proxy_ca_custody::CREDENTIALS_DIRECTORY_ENV, dir);
            }
            None => {
                command.env_remove(ah_proxy_ca_custody::CREDENTIALS_DIRECTORY_ENV);
            }
        }
        command
    }

    /// Run `serve-remote` for a start that must fail: its output once it
    /// exits, which must be within `within` (a proxy that starts instead
    /// is killed and the test fails).
    pub fn run_to_exit(&self, within: Duration) -> std::process::Output {
        let mut command = self.serve_command();
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn serve-remote");
        let deadline = std::time::Instant::now() + within;
        while child.try_wait().expect("poll serve-remote").is_none() {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let output = child.reliable_wait_with_output().expect("collect serve-remote");
                panic!(
                    "serve-remote did not exit within {within:?}: it started\n{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        child.reliable_wait_with_output().expect("collect serve-remote")
    }

    pub async fn start(&self, log: &mut TestLog, run: &str) -> ProxyProcess {
        let stdout_path = self.work.join(format!("proxy-{run}.stdout"));
        let stderr_path = self.work.join(format!("proxy-{run}.stderr"));
        let mut command = self.serve_command();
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
    pub fn rotate_ca(&self, log: &mut TestLog) {
        let mut command = Command::new(proxy_binary());
        drop_ambient_proxy_env(&mut command);
        let output = command
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["serve-remote", "rotate-ca", "--state-dir"])
            .arg(&self.state_dir)
            .args(["--public-name", PUBLIC_NAME])
            .reliable_output()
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

pub struct ProxyProcess {
    pub child: Child,
    pub stdout_path: PathBuf,
    pub stderr_path: PathBuf,
    pub addr: Option<SocketAddr>,
    pub ca_sha256: String,
}

impl Drop for ProxyProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ProxyProcess {
    pub async fn wait_ready(&mut self, log: &mut TestLog) {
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

    pub fn addr(&self) -> SocketAddr {
        self.addr.expect("proxy address")
    }

    /// Open a capture session for `agent` (the host's default account) with
    /// [`VALID_TOKEN`] and return the `Proxy-Authorization` value that names
    /// it.
    pub async fn session_auth_for(&self, ca_pem: &str, agent: &str) -> String {
        let response = open_capture_session(
            self.addr(),
            ca_pem,
            VALID_TOKEN,
            &serde_json::json!({ "ah_session_id": "test-ah-session", "agent": agent }),
        )
        .await;
        assert_eq!(
            response.status,
            201,
            "capture session for {agent}: {}",
            response.body_text()
        );
        basic(&capture_session_id(&response), VALID_TOKEN)
    }

    /// [`ProxyProcess::session_auth_for`] the agent whose default account is
    /// presented to `host` (`api.openai.com`: Codex; otherwise Claude).
    pub async fn session_auth_for_host(&self, ca_pem: &str, host: &str) -> String {
        let agent = if host == "api.openai.com" {
            "codex"
        } else {
            "claude"
        };
        self.session_auth_for(ca_pem, agent).await
    }

    /// A Claude capture session's `Proxy-Authorization` value.
    pub async fn session_auth(&self, ca_pem: &str) -> String {
        self.session_auth_for(ca_pem, "claude").await
    }

    /// Everything the process wrote so far.
    pub fn output(&self) -> String {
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

pub fn client_config(ca_pem: &str) -> Arc<ClientConfig> {
    client_config_with_alpn(ca_pem, b"http/1.1")
}

pub fn client_config_with_alpn(ca_pem: &str, alpn: &[u8]) -> Arc<ClientConfig> {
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
pub async fn listener_tls(
    addr: SocketAddr,
    ca_pem: &str,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await?;
    TlsConnector::from(client_config(ca_pem))
        .connect(ServerName::try_from(PUBLIC_NAME).expect("server name"), tcp)
        .await
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Write `request`, read until the peer closes, and parse the response.
pub async fn exchange<S>(stream: &mut S, request: &[u8]) -> HttpResponse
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

pub fn parse_response(raw: &[u8]) -> HttpResponse {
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

pub fn dechunk(mut input: &[u8]) -> Vec<u8> {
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
pub async fn fetch(addr: SocketAddr, ca_pem: &str, request: &str) -> HttpResponse {
    let mut tls = listener_tls(addr, ca_pem).await.expect("TLS to listener");
    exchange(&mut tls, request.as_bytes()).await
}

pub fn get(path: &str, auth: Option<&str>) -> String {
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    format!("GET {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{auth}\r\n")
}

pub fn post(path: &str, auth: Option<&str>, body: &str) -> String {
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "POST {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nx-test-header: preserved\r\n{auth}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// `Proxy-Authorization: Basic base64(<capture-session-id>:<token>)`.
pub fn basic(capture_session_id: &str, token: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{capture_session_id}:{token}"))
    )
}

/// `POST /.well-known/agent-harbor/capture-sessions` with `token`.
pub async fn open_capture_session(
    addr: SocketAddr,
    ca_pem: &str,
    token: &str,
    body: &serde_json::Value,
) -> HttpResponse {
    fetch(
        addr,
        ca_pem,
        &post(
            "/.well-known/agent-harbor/capture-sessions",
            Some(&bearer(token)),
            &body.to_string(),
        ),
    )
    .await
}

/// The id of a `201` capture-session response.
pub fn capture_session_id(response: &HttpResponse) -> String {
    let json: serde_json::Value =
        serde_json::from_slice(&response.body).expect("capture-session response is JSON");
    json["capture_session_id"].as_str().expect("capture_session_id").to_string()
}

/// The `error` code of a JSON refusal body.
pub fn error_code(response: &HttpResponse) -> String {
    serde_json::from_slice::<serde_json::Value>(&response.body)
        .ok()
        .and_then(|json| json["error"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Send `CONNECT target` over TLS to the listener. Returns the response head
/// and, on `200`, the open tunnel.
pub async fn connect_tunnel(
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
pub async fn tunnel_tls<S>(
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

pub fn intercepted_post(body: &str) -> String {
    intercepted_post_to(PROVIDER_HOST, "/v1/messages", body)
}

pub fn intercepted_post_to(host: &str, target: &str, body: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Like [`exchange`], but `None` when the peer closes or fails without
/// sending a response head (a refused connection).
pub async fn try_exchange<S>(stream: &mut S, request: &[u8]) -> Option<HttpResponse>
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
pub async fn authenticated_tunnel_tls(
    proxy: &ProxyProcess,
    ca_pem: &str,
    connect_host: &str,
    sni: &str,
    alpn: &[u8],
) -> std::io::Result<tokio_rustls::client::TlsStream<tokio_rustls::client::TlsStream<TcpStream>>> {
    let auth = proxy.session_auth_for_host(ca_pem, connect_host).await;
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        ca_pem,
        &format!("{connect_host}:443"),
        Some(&auth),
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
pub async fn h2_post_status<S>(tls: S, authority: &str) -> anyhow::Result<u16>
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
pub fn assert_no_key_material(log: &mut TestLog, label: &str, haystack: &str, key_pem: &str) {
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

pub fn spki_of_cert(cert_pem: &str) -> Vec<u8> {
    let der = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .next()
        .expect("one certificate")
        .expect("certificate PEM");
    let (_, cert) = x509_parser::parse_x509_certificate(der.as_ref()).expect("parse certificate");
    cert.public_key().raw.to_vec()
}

pub fn fetch_json(response: &HttpResponse) -> serde_json::Value {
    serde_json::from_slice(&response.body).expect("proxy-ca.json is JSON")
}

#[cfg(unix)]
pub fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

/// An HTTP/2 connection inside an authenticated tunnel to `host`: long-lived
/// tunnels carry HTTP/2 (an HTTP/1.1 tunnel serves one request).
pub async fn h2_tunnel(
    proxy: &ProxyProcess,
    ca_pem: &str,
    host: &str,
    auth: &str,
) -> h2::client::SendRequest<bytes::Bytes> {
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head:?}");
    let tls = TlsConnector::from(client_config_with_alpn(ca_pem, b"h2"))
        .connect(
            ServerName::try_from(host.to_string()).expect("server name"),
            tunnel.expect("tunnel"),
        )
        .await
        .expect("h2 TLS inside the tunnel");
    let (client, connection) = h2::client::handshake(tls).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// One POST stream on an open HTTP/2 connection with `x-api-key: api_key`;
/// status and body.
pub async fn h2_post(
    client: &mut h2::client::SendRequest<bytes::Bytes>,
    host: &str,
    api_key: &str,
    request_body: &'static str,
) -> (u16, String) {
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{host}/v1/messages"))
        .header("content-type", "application/json")
        .header("x-api-key", api_key)
        .body(())
        .expect("h2 request");
    let ready = timeout(STEP_TIMEOUT, client.clone().ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    *client = ready;
    let (response, mut send) = client.send_request(request, false).expect("send h2 request");
    send.send_data(bytes::Bytes::from_static(request_body.as_bytes()), true)
        .expect("send h2 body");
    let response = timeout(STEP_TIMEOUT, response)
        .await
        .expect("h2 response timed out")
        .expect("h2 response");
    let status = response.status().as_u16();
    let mut body = response.into_body();
    let mut text = Vec::new();
    while let Some(chunk) = timeout(STEP_TIMEOUT, body.data()).await.expect("h2 body timed out") {
        let chunk = chunk.expect("h2 body chunk");
        let _ = body.flow_control().release_capacity(chunk.len());
        text.extend_from_slice(&chunk);
    }
    (status, String::from_utf8_lossy(&text).into_owned())
}
