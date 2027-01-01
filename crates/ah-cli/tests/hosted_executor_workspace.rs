// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosted workspaces are served by the executor that holds them
//! (`specs/Hosted-Tenant-Isolation.md` design rule 11, §"The server's own
//! filesystem", Batch E1).
//!
//! Every test runs a served, real-hosted, BYO-gated server (forced-RLS
//! PostgreSQL migrated by `ah-migrate`, the restricted request / maintenance /
//! worker / gateway logins) for two organizations, each with its own executor
//! connected over mTLS QUIC to an in-process executor gateway: the production
//! access-point connection handler ([`handle_executor_connection`]) and the
//! production command-dispatch pass ([`command_dispatch_worker::drain_once_concurrent`]).
//! Each executor serves the pull-RPCs with the production
//! [`InVmLocalServices`], whose hosted-workspace verb
//! ([`ah_cli::server::executor_workspace`]) is what is under test.
//!
//! The two executors run in this process on one disk. Each is given a
//! directory of its own that stands for its machine's filesystem: a workspace
//! path the server names (`/e1/<run>/task`) is resolved below that directory,
//! as it would be on that machine ([`MachineServices`]). So both organizations
//! can name the SAME workspace path and still have two workspaces, exactly as
//! two organizations' executors do. An agent run (`ExecuteAgent`) is recorded
//! and held open, so every task's sessions are live while their state is read.
//!
//! What each test proves, for its route family:
//!
//! - it works against the workspace on the executor's disk;
//! - the hosted server's own disk is never touched: the tenant-named path does
//!   not exist on the server, and nothing the tests write reaches the server's
//!   data directory;
//! - another organization's resource answers exactly as a missing one;
//! - organization B, naming the same workspace path as A, never reads A's
//!   files;
//! - an executor that is not connected answers `503 executor_unavailable`;
//! - a path that escapes the workspace is refused on the executor.

#![allow(clippy::too_many_lines)]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_cli::agent::access_point::{
    ExecutorConnectionContext, ExecutorRegistry, gateway_node_id, handle_executor_connection,
};
use ah_cli::agent::command_dispatch_worker;
use ah_cli::server::executor_workspace::{
    ExecutorWorkspaceState, IdentityMode, WorkspaceOpReply, WorkspaceOpRequest,
    WorkspaceRootPolicy, serve,
};
use ah_cli::server::in_vm_local_services::InVmLocalServices;
use ah_cli::server::pull_rpc_dispatcher::{
    ExecuteAgentRequest, ExecutorEpochFence, LocalServices, serve_connection_fenced,
};
use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello};
use ah_connectivity::install_default_crypto_provider;
use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, PullRpcRequest,
    PullRpcResponse, SessionDiffPayload, WorkspaceOp, WorkspaceResult, WorkspaceScope,
};
use ah_identity_provider::PeerPolicy;
use ah_local_db::{
    AnyPool, CommandState, CommandStore, DEFAULT_CELL_ID, Database, EnqueueCommand,
    ExecutorGatewayStore, PoolConfig, ServerNodeStore, shard_id_for,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::executor_routing::StaticExecutorRouter;
use ah_rest_server::git_invocation::NULL_DEVICE;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use quinn::{ClientConfig, Endpoint};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};
use reqwest::StatusCode;
use rustls::RootCertStore;
use rustls::SignatureScheme;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as RustlsDn, Error as RustlsError};
use serde_json::{Value, json};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use tokio::sync::Mutex;
use tokio::time::timeout;

const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// The directory on each executor's disk that stands for its daemon state
/// (enrollment identity, SVID key): never served as a workspace.
const DAEMON_STATE_DIR: &str = "daemon-state";
const TRUST_DOMAIN: &str = "executors.agentharbor.test";
const JWT_SECRET: &str = "hosted-executor-workspace-test-secret-long-enough-for-hmac";
const JWT_ISSUER: &str = "https://platform.agentharbor.test";
const JWT_AUDIENCE: &str = "agent-harbor-rest";
const WORKER_PASSWORD: &str = "ah_e1_worker_pw";
const GATEWAY_PASSWORD: &str = "ah_e1_gateway_pw";

// ---------------------------------------------------------------------------
// Logging (one log file per test; its path is printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/cli");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let path = directory.join(format!(
            "hosted-executor-workspace-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
        self.file.flush().expect("flush the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

// ---------------------------------------------------------------------------
// The executor CA, SVIDs and the mTLS QUIC configs
// ---------------------------------------------------------------------------

struct TestCa {
    cert: Certificate,
    key: KeyPair,
}

fn generate_test_ca() -> TestCa {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "AH E1 Workspace Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let key = KeyPair::generate().expect("CA key");
    let cert = params.self_signed(&key).expect("self-sign CA");
    TestCa { cert, key }
}

fn executor_spiffe_id(executor_id: &str) -> String {
    format!("spiffe://{TRUST_DOMAIN}/ah/executor/{executor_id}")
}

struct Svid {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    serial_hex: String,
}

fn issue_leaf(ca: &TestCa, spiffe_id: &str, dns_names: &[&str], client: bool) -> Svid {
    let mut params =
        CertificateParams::new(dns_names.iter().map(|d| d.to_string()).collect::<Vec<_>>())
            .expect("leaf params");
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![if client {
        ExtendedKeyUsagePurpose::ClientAuth
    } else {
        ExtendedKeyUsagePurpose::ServerAuth
    }];
    params.subject_alt_names.push(SanType::URI(
        spiffe_id.to_string().try_into().expect("SPIFFE URI SAN"),
    ));
    let mut serial = uuid::Uuid::new_v4().as_bytes().to_vec();
    serial[0] = 0x10 | (serial[0] & 0x0f);
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    let serial_hex = serial.iter().map(|byte| format!("{byte:02x}")).collect();
    let key = KeyPair::generate().expect("leaf key");
    let cert = params.signed_by(&key, &ca.cert, &ca.key).expect("sign leaf");
    Svid {
        cert_der: cert.der().to_vec(),
        key_der: key.serialize_der(),
        serial_hex,
    }
}

#[derive(Debug)]
struct ExecutorCertVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    policy: PeerPolicy,
}

impl ClientCertVerifier for ExecutorCertVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        self.inner.root_hint_subjects()
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        self.inner.verify_client_cert(end_entity, intermediates, now)?;
        self.policy
            .validate_peer_cert(end_entity.as_ref())
            .map_err(|err| RustlsError::General(err.to_string()))?;
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn gateway_server_config(ca: &TestCa) -> quinn::ServerConfig {
    install_default_crypto_provider();
    let server = issue_leaf(
        ca,
        &format!("spiffe://{TRUST_DOMAIN}/ah/access-point"),
        &["localhost"],
        false,
    );
    let mut roots = RootCertStore::empty();
    roots.add(ca.cert.der().clone()).expect("add CA to server roots");
    let verifier = Arc::new(ExecutorCertVerifier {
        inner: WebPkiClientVerifier::builder(Arc::new(roots)).build().expect("client verifier"),
        policy: PeerPolicy::SanAllowlist {
            allowed_dns: Vec::new(),
            allowed_uris: vec![format!("spiffe://{TRUST_DOMAIN}/ah/executor/*")],
        },
    });
    let mut crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from(server.cert_der)],
            PrivateKeyDer::try_from(server.key_der).expect("server key"),
        )
        .expect("server TLS config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("QUIC server config"),
    ))
}

fn executor_client_config(ca: &TestCa, svid: &Svid) -> ClientConfig {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(ca.cert.der().clone()).expect("add CA to client roots");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![CertificateDer::from(svid.cert_der.clone())],
            PrivateKeyDer::try_from(svid.key_der.clone()).expect("client key"),
        )
        .expect("client TLS config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("QUIC client config"),
    ))
}

// ---------------------------------------------------------------------------
// The executor's machine: the production in-VM services on a disk of its own
// ---------------------------------------------------------------------------

/// One recorded agent run.
#[derive(Debug, Clone)]
struct AgentRun {
    session_id: String,
    cwd: Option<String>,
    prompt: Option<String>,
    /// The assembled prompt the command carried (`ExecuteAgent`'s
    /// `prompt_snapshot`), as the executor received it.
    prompt_snapshot: Option<String>,
}

/// The agent runs a test ends itself ([`Cell::finish_run`]), by session id:
/// the exit code each run answers with.
type RunExits = Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<i32>>>>;

/// The production [`InVmLocalServices`] on a directory that stands for this
/// executor's machine: every workspace root the server names is resolved below
/// `disk`, as that path would be on its own machine. An agent run is recorded
/// and held open until the test ends it ([`Cell::finish_run`]) or the cell
/// stops, so a task's sessions stay live.
struct MachineServices {
    inner: InVmLocalServices,
    disk: PathBuf,
    runs: Arc<Mutex<Vec<AgentRun>>>,
    exits: RunExits,
    /// The sessions the server said ended (`EndSession`).
    ended: Arc<Mutex<Vec<String>>>,
}

impl MachineServices {
    fn on_disk(&self, root: &str) -> String {
        if Path::new(root).starts_with(&self.disk) {
            // Already a path on this machine (one the executor answered with,
            // such as a fork it materialized).
            return root.to_string();
        }
        self.disk
            .join(root.trim_start_matches(['/', '\\']))
            .to_string_lossy()
            .into_owned()
    }
}

#[async_trait::async_trait]
impl LocalServices for MachineServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "diff of {session_id}"
        )))
    }

    async fn read_branch_file(
        &self,
        _branch: &str,
        _path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }

    async fn write_branch_file(
        &self,
        _branch: &str,
        _path: &str,
        _bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let session_id = request.session_id.unwrap_or_default().to_string();
        let (exit, exited) = tokio::sync::oneshot::channel();
        self.exits.lock().await.insert(session_id.clone(), exit);
        self.runs.lock().await.push(AgentRun {
            session_id,
            cwd: request.cwd.map(|cwd| self.on_disk(cwd)),
            prompt: request.prompt.map(str::to_string),
            prompt_snapshot: request.prompt_snapshot.map(str::to_string),
        });
        // The agent keeps running until the test ends it, or for the rest of
        // the test.
        match exited.await {
            Ok(exit_code) => Ok(AgentExitPayload {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
                output_files: Vec::new(),
            }),
            Err(_) => std::future::pending().await,
        }
    }

    async fn workspace(
        &self,
        session_id: &str,
        root: &str,
        op: WorkspaceOp,
    ) -> Result<WorkspaceResult, PullRpcError> {
        self.inner.workspace(session_id, &self.on_disk(root), op).await
    }

    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        self.ended.lock().await.push(session_id.to_string());
        self.inner.end_session(session_id).await
    }
}

/// One organization: its owner (the bearer's subject), its active team, and
/// its executor with the directory that is that executor's disk.
struct Tenant {
    label: &'static str,
    org_id: String,
    team_id: String,
    executor_id: String,
    bearer: String,
    svid: Svid,
    disk: tempfile::TempDir,
    runs: Arc<Mutex<Vec<AgentRun>>>,
    exits: RunExits,
    /// The sessions the server told this executor ended (`EndSession`).
    ended: Arc<Mutex<Vec<String>>>,
    /// The features this executor advertises on `Hello`.
    features: Vec<&'static str>,
}

impl Tenant {
    /// `path` (a workspace path the server names) on this executor's disk.
    fn on_disk(&self, path: &str) -> PathBuf {
        self.disk.path().join(path.trim_start_matches(['/', '\\']))
    }
}

/// A connected executor: its QUIC connection and what serves it.
struct ExecutorLink {
    connection: quinn::Connection,
    _endpoint: Endpoint,
    _serving: tokio::task::JoinHandle<()>,
}

/// Who a request is sent as.
enum Auth<'a> {
    /// The tenant's user, with `X-AH-Tenant` / `X-AH-Team`.
    Member(&'a Tenant),
    /// A task-scoped SDK token.
    Sdk(&'a str),
}

struct Response {
    status: StatusCode,
    body: Value,
    text: String,
    headers: reqwest::header::HeaderMap,
}

fn bearer(user_id: &str, email: &str, org_id: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "sub": user_id,
        "email": email,
        "org_id": org_id,
        "tenant_id": null,
        "role": null,
        "iss": JWT_ISSUER,
        "aud": JWT_AUDIENCE,
        "exp": now + 3_600,
        "iat": now,
    });
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("sign a test access token");
    format!("Bearer {token}")
}

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").unwrap_or_default();
    assert!(
        url.starts_with("postgres:") || url.starts_with("postgresql:"),
        "DATABASE_URL must name the real ephemeral PostgreSQL \
         (scripts/with-ephemeral-postgres.sh); refusing a vacuous pass"
    );
    url
}

fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has a scheme");
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(authority, _)| authority)
        .unwrap_or(authority_and_path);
    match query {
        Some(query) => format!("{scheme}://{authority}/{dbname}?{query}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has a scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
}

async fn any_pool(url: &str) -> AnyPool {
    install_default_drivers();
    AnyPoolOptions::new()
        .max_connections(5)
        .connect(url)
        .await
        .unwrap_or_else(|error| panic!("connect to {url}: {error}"))
}

/// A served real-hosted BYO deployment, its gateway, and two organizations
/// with one connected executor each.
struct Cell {
    log: std::sync::Mutex<TestLog>,
    admin: AnyPool,
    names: PgNames,
    fixture: HostedFixture,
    gateway_db: Arc<Database>,
    ca: TestCa,
    gateway_addr: std::net::SocketAddr,
    presence: Arc<ExecutorPresenceRegistry>,
    a: Tenant,
    b: Tenant,
    /// A second executor of organization A, when the test asked for one
    /// ([`Cell::with_second_executor`]): it alone advertises
    /// [`SECOND_EXECUTOR_FEATURE`].
    a2: Option<Tenant>,
    links: Mutex<HashMap<&'static str, ExecutorLink>>,
    /// The delivery worker's login, which enqueues the raw commands.
    worker_url: String,
    /// The served server's base URL; a restart serves at a new one.
    base: std::sync::Mutex<String>,
    /// The served server's configuration, to start another instance of it.
    config: ServerConfig,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    client: reqwest::Client,
    /// The hosted server's own data directory (`recordings_dir`), which every
    /// test proves stays free of tenant content.
    server_dir: tempfile::TempDir,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<Result<(), ah_rest_server::error::ServerError>>>,
    /// The served server's own background tasks.
    server_background: Vec<tokio::task::AbortHandle>,
    background: Vec<tokio::task::AbortHandle>,
    _ca_files: tempfile::TempDir,
}

/// The feature only organization A's second executor advertises, so a
/// sub-session requiring it is placed there and nowhere else.
const SECOND_EXECUTOR_FEATURE: &str = "gpu.metal";

/// The capability an executor that delivers `ExecuteAgent`'s assembled prompt
/// advertises (Enabled-Practices EP2), which placing a session the server
/// assembles a prompt for requires.
const PROMPT_SNAPSHOT_FEATURE: &str = ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE;

/// The capability an executor that understands `EndSession` advertises
/// (Executor-Enrollment §6.3, §6.8; Batch K2c-1).
const SESSION_END_FEATURE: &str = ah_executor_control_proto::SESSION_END_FEATURE;

impl Cell {
    async fn new(name: &str) -> Self {
        Self::build(name, None).await
    }

    /// A cell whose organization A has a second connected executor
    /// ([`Cell::a2`]).
    async fn with_second_executor(name: &str) -> Self {
        Self::build(
            name,
            Some(vec![SECOND_EXECUTOR_FEATURE, PROMPT_SNAPSHOT_FEATURE]),
        )
        .await
    }

    /// A cell whose organization A has a second connected executor that
    /// advertises exactly `features`.
    async fn with_second_executor_advertising(name: &str, features: Vec<&'static str>) -> Self {
        Self::build(name, Some(features)).await
    }

    async fn build(name: &str, second_executor: Option<Vec<&'static str>>) -> Self {
        let log = TestLog::new(name);
        let ca = generate_test_ca();
        let admin_url = postgres_url();
        let dbname = format!("e1ws_{}", uniq());
        let admin_server = any_pool(&admin_url).await;
        sqlx::raw_sql(&format!("CREATE DATABASE {dbname}"))
            .execute(&admin_server)
            .await
            .expect("create the fixture database");
        admin_server.close().await;
        let url = url_with_database(&admin_url, &dbname);
        let mut names = PgNames::with_suffix(&uniq());
        names.schema = "public".to_string();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/cli");
        let fixture = HostedFixture::with_database(&log_dir, &admin_url, &dbname, &names);
        run_migration(MigrationConfig {
            migration_database_url: url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await
        .expect("migrate and converge the hosted catalog");
        let admin = any_pool(&url).await;
        let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
        let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
        let worker_role = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("delivery worker role");
        let gateway_role =
            ah_local_db::hosted_executor_gateway_role(&names.worker).expect("gateway role");
        sqlx::raw_sql(&format!(
            "ALTER ROLE {worker_role} LOGIN PASSWORD '{WORKER_PASSWORD}'; \
             ALTER ROLE {worker_role} SET search_path = public; \
             ALTER ROLE {gateway_role} PASSWORD '{GATEWAY_PASSWORD}'; \
             ALTER ROLE {gateway_role} SET search_path = public;"
        ))
        .execute(&admin)
        .await
        .expect("give the restricted logins credentials");
        let worker_url = url_with_login(&url, &worker_role, WORKER_PASSWORD);
        let raw_worker_url = worker_url.clone();
        let gateway_db = Arc::new(
            Database::connect_existing_postgres(
                &url_with_login(&url, &gateway_role, GATEWAY_PASSWORD),
                &PoolConfig::default(),
            )
            .await
            .expect("connect as the executor-gateway login"),
        );
        ah_local_db::verify_executor_gateway_database(&gateway_db)
            .await
            .expect("the gateway login passes the gateway's startup probe");

        let a = Self::seed_tenant(&admin, &ca, "a").await;
        let b = Self::seed_tenant(&admin, &ca, "b").await;
        let a2 = match second_executor {
            Some(features) => Some(Self::seed_executor(&admin, &ca, &a, "a2", features).await),
            None => None,
        };

        // The gateway: the production connection handler behind one endpoint,
        // and the production concurrent dispatch pass.
        let endpoint = Endpoint::server(gateway_server_config(&ca), "127.0.0.1:0".parse().unwrap())
            .expect("bind the gateway endpoint");
        let gateway_addr = endpoint.local_addr().expect("gateway address");
        ServerNodeStore::new(gateway_db.pool())
            .register(
                &gateway_node_id(),
                env!("CARGO_PKG_VERSION"),
                &gateway_addr.to_string(),
            )
            .await
            .expect("register the gateway node");
        let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
        let mut background = Vec::new();
        {
            let context = ExecutorConnectionContext {
                registry: ExecutorRegistry::new(),
                presence: Some(presence.clone()),
                expected_tenant_id: "unused-on-postgres".to_string(),
                database: Some(gateway_db.clone()),
                executor_router: Some(Arc::new(StaticExecutorRouter::new())),
                host_registry: None,
                credential_key: None,
                recording_upload_tokens: None,
            };
            background.push(
                tokio::spawn(async move {
                    while let Some(incoming) = endpoint.accept().await {
                        let Ok(connection) = incoming.await else {
                            continue;
                        };
                        let context = context.clone();
                        tokio::spawn(async move {
                            let _ = handle_executor_connection(connection, context).await;
                        });
                    }
                })
                .abort_handle(),
            );
            let pool = gateway_db.pool().clone();
            let presence = presence.clone();
            background.push(
                tokio::spawn(async move {
                    loop {
                        command_dispatch_worker::drain_once_concurrent(
                            &pool,
                            &presence,
                            &gateway_node_id(),
                            None,
                        )
                        .await;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .abort_handle(),
            );
        }

        // The served hosted server.
        let ca_files = tempfile::tempdir().expect("CA files");
        let ca_cert = ca_files.path().join("executor-ca.pem");
        let ca_key = ca_files.path().join("executor-ca-key.pem");
        std::fs::write(&ca_cert, ca.cert.pem()).expect("write the executor CA");
        std::fs::write(&ca_key, ca.key.serialize_pem()).expect("write the executor CA key");
        let server_dir = tempfile::tempdir().expect("the server's data directory");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: request_url.clone(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(JWT_SECRET.to_string()),
            jwt_issuers: Some(vec![JWT_ISSUER.to_string()]),
            jwt_audiences: Some(vec![JWT_AUDIENCE.to_string()]),
            recordings_dir: Some(server_dir.path().to_path_buf()),
            platform: PlatformConfig {
                enabled: true,
                local_identity_fixtures_enabled: false,
                billing_service_url: None,
                serving_database_url: Some(request_url),
                worker_database_url: Some(worker_url),
                maintenance_database_url: Some(maintenance_url),
                org_context_signer: Some(test_support::org_context_signer_for_tests()),
                sso_secrets_kek: Some((vec![0x11u8; 32], "e1-test-kek".to_string())),
                canonical_origin: None,
                front_door_origin_hosts: Vec::new(),
                marketing_root: None,
                executor_svid_ca_cert_path: Some(ca_cert),
                executor_svid_ca_key_path: Some(ca_key),
                executor_trust_domain: Some(TRUST_DOMAIN.to_string()),
                executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
                byo_executor_enabled: true,
                managed_executor_enabled: false,
                self_enroll_mints_per_minute: None,
                sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
                executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(
                    &[0x6eu8; 32],
                ),
                max_session_lifetime_secs: None,
                executor_svid_lifetime_secs: None,
            },
            hosted_pg_names: Some(names.clone()),
            ..Default::default()
        };
        let (base, sdk_tokens, shutdown, handle, server_background) =
            Box::pin(Self::serve(config.clone())).await;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client");

        let cell = Self {
            log: std::sync::Mutex::new(log),
            admin,
            names,
            fixture,
            gateway_db,
            ca,
            gateway_addr,
            presence,
            a,
            b,
            a2,
            links: Mutex::new(HashMap::new()),
            worker_url: raw_worker_url,
            base: std::sync::Mutex::new(base),
            config,
            sdk_tokens,
            client,
            server_dir,
            shutdown: Some(shutdown),
            server: Some(handle),
            server_background,
            background,
            _ca_files: ca_files,
        };
        cell.record(format!(
            "org a={} executor={} | org b={} executor={}",
            cell.a.org_id, cell.a.executor_id, cell.b.org_id, cell.b.executor_id
        ));
        cell.connect(&cell.a).await;
        cell.connect(&cell.b).await;
        if let Some(a2) = cell.a2.as_ref() {
            cell.connect(a2).await;
        }
        cell
    }

    /// Boot and serve one instance of the production hosted server with
    /// `config`: its base URL, SDK token issuer, shutdown signal, task and
    /// background tasks.
    #[allow(clippy::type_complexity)]
    async fn serve(
        config: ServerConfig,
    ) -> (
        String,
        Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<Result<(), ah_rest_server::error::ServerError>>,
        Vec<tokio::task::AbortHandle>,
    ) {
        let dependencies = Box::pin(DefaultServerDependencies::new(config.clone()))
            .await
            .expect("hosted dependencies");
        let (state, server_background) = dependencies.into_state_with_abort_handles();
        let sdk_tokens = Arc::clone(&state.sdk_tokens);
        let server = Box::pin(Server::with_state(config, state))
            .await
            .expect("the production hosted server accepts the restricted principals");
        let bound = server.bind().await.expect("bind the hosted server");
        let base = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        (base, sdk_tokens, shutdown, handle, server_background)
    }

    /// Stop the served server the way production does, and serve a new
    /// instance of the same deployment: a restart. The new instance recovers
    /// every incomplete placement at boot.
    async fn restart_server(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(server) = self.server.take() {
            let _ = timeout(STEP_TIMEOUT, server).await;
        }
        for handle in self.server_background.drain(..) {
            handle.abort();
        }
        let (base, _sdk_tokens, shutdown, handle, server_background) =
            Box::pin(Self::serve(self.config.clone())).await;
        *self.base.lock().unwrap_or_else(|poison| poison.into_inner()) = base.clone();
        self.shutdown = Some(shutdown);
        self.server = Some(handle);
        self.server_background = server_background;
        self.record(format!("restarted the hosted server at {base}"));
    }

    /// A further executor of `owner`'s organization and team, with its own
    /// SVID and disk, advertising `features`.
    async fn seed_executor(
        admin: &AnyPool,
        ca: &TestCa,
        owner: &Tenant,
        label: &'static str,
        features: Vec<&'static str>,
    ) -> Tenant {
        let executor_id = format!("e1-{label}-executor-{}", uniq());
        let svid = issue_leaf(ca, &executor_spiffe_id(&executor_id), &[], true);
        let now = chrono::Utc::now().timestamp();
        ah_local_db::IssuedSvidStore::new(admin)
            .record_issued(&ah_local_db::IssuedSvidRow {
                serial_hex: svid.serial_hex.clone(),
                tenant: owner.org_id.clone(),
                team_id: Some(owner.team_id.clone()),
                owner_user_id: None,
                project: None,
                vm_id: executor_id.clone(),
                spiffe_id: executor_spiffe_id(&executor_id),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record the second executor's SVID");
        Tenant {
            label,
            org_id: owner.org_id.clone(),
            team_id: owner.team_id.clone(),
            executor_id,
            bearer: owner.bearer.clone(),
            svid,
            disk: tempfile::tempdir().expect("the second executor's disk"),
            runs: Arc::new(Mutex::new(Vec::new())),
            exits: Arc::new(Mutex::new(HashMap::new())),
            ended: Arc::new(Mutex::new(Vec::new())),
            features,
        }
    }

    /// The served server's base URL.
    fn base(&self) -> String {
        self.base.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// Organization A's second executor ([`Cell::with_second_executor`]).
    fn a2(&self) -> &Tenant {
        self.a2.as_ref().expect("the cell has a second executor for organization A")
    }

    /// End `session_id`'s agent run on `tenant`'s executor with `exit_code`.
    async fn finish_run(&self, tenant: &Tenant, session_id: &str, exit_code: i32) {
        self.wait_run(tenant, session_id).await;
        let exit = tenant
            .exits
            .lock()
            .await
            .remove(session_id)
            .unwrap_or_else(|| panic!("{session_id} runs on the {} executor", tenant.label));
        let _ = exit.send(exit_code);
        self.record(format!(
            "ended {session_id}'s run on the {} executor with {exit_code}",
            tenant.label
        ));
    }

    async fn seed_tenant(admin: &AnyPool, ca: &TestCa, label: &'static str) -> Tenant {
        let email = format!("e1-{label}-{}@example.test", uniq());
        let user_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, 'E1 user', 1)",
        )
        .bind(&user_id)
        .bind(&email)
        .execute(admin)
        .await
        .expect("seed a user");
        let org_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, 'E1 Org', $2, 'active', 'team')",
        )
        .bind(&org_id)
        .bind(format!("e1-{label}-{}", uniq()))
        .execute(admin)
        .await
        .expect("seed an organization");
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&org_id)
        .bind(&user_id)
        .execute(admin)
        .await
        .expect("make the user the organization's owner");
        let team_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ($1, $2::uuid, 'E1 team', $3, 'active')",
        )
        .bind(&team_id)
        .bind(&org_id)
        .bind(format!("e1-{label}-team-{}", uniq()))
        .execute(admin)
        .await
        .expect("seed a team");
        sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
             VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
        )
        .bind(format!("membership-{}", uniq()))
        .bind(&team_id)
        .bind(&org_id)
        .bind(&user_id)
        .execute(admin)
        .await
        .expect("make the user a team member");
        let executor_id = format!("e1-{label}-executor-{}", uniq());
        let svid = issue_leaf(ca, &executor_spiffe_id(&executor_id), &[], true);
        let now = chrono::Utc::now().timestamp();
        ah_local_db::IssuedSvidStore::new(admin)
            .record_issued(&ah_local_db::IssuedSvidRow {
                serial_hex: svid.serial_hex.clone(),
                tenant: org_id.clone(),
                team_id: Some(team_id.clone()),
                owner_user_id: None,
                project: None,
                vm_id: executor_id.clone(),
                spiffe_id: executor_spiffe_id(&executor_id),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record the executor's SVID");
        Tenant {
            label,
            bearer: bearer(&user_id, &email, &org_id),
            org_id,
            team_id,
            executor_id,
            svid,
            disk: tempfile::tempdir().expect("the executor's disk"),
            runs: Arc::new(Mutex::new(Vec::new())),
            exits: Arc::new(Mutex::new(HashMap::new())),
            ended: Arc::new(Mutex::new(Vec::new())),
            // An executor of this build delivers an assembled prompt
            // (Enabled-Practices EP2) and understands `EndSession`
            // (Executor-Enrollment §6.3), and says so.
            features: vec![PROMPT_SNAPSHOT_FEATURE, SESSION_END_FEATURE],
        }
    }

    fn record(&self, message: impl AsRef<str>) {
        self.log.lock().unwrap_or_else(|poison| poison.into_inner()).record(message);
    }

    /// Connect `tenant`'s executor to the gateway and wait until its lease is
    /// live, so placement and the workspace verb can reach it.
    async fn connect(&self, tenant: &Tenant) {
        let mut endpoint =
            Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
        endpoint.set_default_client_config(executor_client_config(&self.ca, &tenant.svid));
        let connection = endpoint
            .connect(self.gateway_addr, "localhost")
            .expect("start the QUIC handshake")
            .await
            .expect("complete the mTLS handshake");
        let (mut send, mut recv) = connection.open_bi().await.expect("open the control stream");
        let mut hello = Hello::new(
            &tenant.executor_id,
            AuthzContext::new(tenant.org_id.clone()),
        );
        hello.features = tenant.features.iter().map(|name| advertised_feature(name)).collect();
        send.write_all(&serde_json::to_vec(&ControlMessage::Hello(hello)).unwrap())
            .await
            .expect("send Hello");
        send.finish().expect("finish the Hello stream");
        let ack = timeout(STEP_TIMEOUT, recv.read_to_end(1024 * 1024))
            .await
            .expect("HelloAck in time")
            .expect("read HelloAck");
        match serde_json::from_slice::<ControlMessage>(&ack).expect("decode HelloAck") {
            ControlMessage::HelloAck(ack) if ack.authorized => {}
            other => panic!("the {} executor was not admitted: {other:?}", tenant.label),
        }
        // The executor serves workspaces anywhere on its disk except its own
        // directories: its snapshot store and its daemon state.
        let disk = dunce::canonicalize(tenant.disk.path()).expect("canonical disk");
        let policy = WorkspaceRootPolicy::new([disk.clone()], [disk.join(DAEMON_STATE_DIR)]);
        let services: Arc<dyn LocalServices> = Arc::new(MachineServices {
            inner: InVmLocalServices::new().with_workspace_state(Arc::new(
                ExecutorWorkspaceState::new(policy)
                    .with_snapshot_root(disk.join(".executor-snapshots"))
                    .with_recordings_root(disk.join(DAEMON_STATE_DIR).join("recordings")),
            )),
            disk,
            runs: tenant.runs.clone(),
            exits: tenant.exits.clone(),
            ended: tenant.ended.clone(),
        });
        let fence_db = Database::open_in_memory().await.expect("executor-local epoch store");
        let fence = ExecutorEpochFence::new(fence_db.pool().clone());
        let serving_connection = connection.clone();
        let serving = tokio::spawn(async move {
            let _keep = fence_db;
            serve_connection_fenced(serving_connection, services, fence).await;
        });
        self.links.lock().await.insert(
            tenant.label,
            ExecutorLink {
                connection,
                _endpoint: endpoint,
                _serving: serving,
            },
        );
        self.wait_lease(tenant, true).await;
        self.record(format!("executor {} connected", tenant.label));
    }

    /// Disconnect `tenant`'s executor and wait until its lease is released.
    async fn disconnect(&self, tenant: &Tenant) {
        if let Some(link) = self.links.lock().await.remove(tenant.label) {
            link.connection.close(0u32.into(), b"test disconnect");
        }
        self.wait_lease(tenant, false).await;
        self.record(format!("executor {} disconnected", tenant.label));
    }

    async fn wait_lease(&self, tenant: &Tenant, live: bool) {
        timeout(STEP_TIMEOUT, async {
            loop {
                let active = ExecutorGatewayStore::new(&self.admin)
                    .active_for_tenant(
                        DEFAULT_CELL_ID,
                        &tenant.org_id,
                        chrono::Utc::now().timestamp(),
                        Some(&tenant.executor_id),
                    )
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                if active == live {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the {} executor's lease never became live={live}",
                tenant.label
            )
        });
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Auth<'_>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Response {
        let base = self.base();
        let mut request = self
            .client
            .request(method.clone(), format!("{base}{path}"))
            .header("host", "agent-harbor.com");
        request = match auth {
            Auth::Member(tenant) => request
                .header(reqwest::header::AUTHORIZATION, &tenant.bearer)
                .header("X-AH-Tenant", &tenant.org_id)
                .header("X-AH-Team", &tenant.team_id),
            Auth::Sdk(token) => request.header(
                reqwest::header::AUTHORIZATION,
                format!("AhSdkToken {token}"),
            ),
        };
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = timeout(STEP_TIMEOUT, request.send())
            .await
            .unwrap_or_else(|_| panic!("{method} {path} did not answer in time"))
            .expect("send the hosted request");
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.expect("read the hosted response");
        self.record(format!("{method} {path} -> {status} {text}"));
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Response {
            status,
            body,
            text,
            headers,
        }
    }

    async fn get(&self, path: &str, auth: Auth<'_>) -> Response {
        self.send(reqwest::Method::GET, path, auth, None, &[]).await
    }

    async fn post(&self, path: &str, auth: Auth<'_>, body: Value) -> Response {
        self.send(reqwest::Method::POST, path, auth, Some(body), &[]).await
    }

    async fn put(&self, path: &str, auth: Auth<'_>, body: Value) -> Response {
        self.send(
            reqwest::Method::PUT,
            path,
            auth,
            Some(body),
            &[("If-Match", "*")],
        )
        .await
    }

    fn sdk_token(&self, tenant: &Tenant, task_id: &str) -> String {
        self.sdk_tokens
            .mint_manager_token_for_tenant(task_id, Some(&tenant.org_id))
            .expect("mint a task-scoped SDK token")
    }

    /// `POST /api/v1/tasks` for a native task pinned to `tenant`'s executor in
    /// `workspace_path` on it; waits until the executor runs its session.
    async fn create_task(
        &self,
        tenant: &Tenant,
        workspace_path: &str,
        extra: Value,
    ) -> (String, String) {
        let mut body = json!({
            "prompt": "e1 hosted workspace task",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "workspace_path": workspace_path,
            "working_copy_mode": "in_place",
            "output": {"format": "text", "flavor": "native"},
            "agents": [{
                "agent": {"software": "Codex", "version": "latest"},
                "model": "e1-model",
                "count": 1,
                "settings": {}
            }],
            "taskExecutor": {"engine": "native"},
            "labels": {"agentHarbor.executorId": tenant.executor_id}
        });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                body.insert(key.clone(), value.clone());
            }
        }
        let response = self.post("/api/v1/tasks", Auth::Member(tenant), body).await;
        assert_eq!(
            response.status,
            StatusCode::CREATED,
            "create the hosted task: {}",
            response.text
        );
        let task_id = response.body["task_id"].as_str().expect("task id").to_string();
        let session_id =
            response.body["session_ids"][0].as_str().expect("root session").to_string();
        self.wait_run(tenant, &session_id).await;
        (task_id, session_id)
    }

    /// Wait until `tenant`'s executor runs `session_id`, and return the run.
    async fn wait_run(&self, tenant: &Tenant, session_id: &str) -> AgentRun {
        timeout(STEP_TIMEOUT, async {
            loop {
                if let Some(run) = tenant
                    .runs
                    .lock()
                    .await
                    .iter()
                    .find(|run| run.session_id == session_id)
                    .cloned()
                {
                    return run;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the {} executor never ran session {session_id}",
                tenant.label
            )
        })
    }

    /// Whether any session ran on `tenant`'s executor.
    async fn ran(&self, tenant: &Tenant, session_id: &str) -> bool {
        tenant.runs.lock().await.iter().any(|run| run.session_id == session_id)
    }

    /// The executor that holds `session_id`'s placement.
    async fn placement(&self, session_id: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT executor_id FROM public.hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(session_id)
        .fetch_optional(&self.admin)
        .await
        .expect("read a placement")
    }

    /// Send one raw workspace request to `tenant`'s executor through the
    /// durable command queue, as the hosted server does, and return its
    /// result. Used to prove the EXECUTOR refuses what the server would never
    /// send.
    async fn raw_workspace(
        &self,
        tenant: &Tenant,
        session_id: &str,
        root: &str,
        op: WorkspaceOp,
    ) -> Result<WorkspaceResult, (String, String)> {
        let command_id = uuid::Uuid::new_v4().to_string();
        let request = PullRpcRequest::Workspace {
            session_id: session_id.to_string(),
            root: root.to_string(),
            op,
        };
        let idempotent = request.is_idempotent();
        let worker = any_pool(&self.worker_url).await;
        CommandStore::new(&worker)
            .enqueue(&EnqueueCommand {
                command_id: command_id.clone(),
                executor_id: tenant.executor_id.clone(),
                cell_id: DEFAULT_CELL_ID.to_string(),
                shard_id: shard_id_for(&tenant.org_id, "session", session_id),
                org_id: tenant.org_id.clone(),
                shard_epoch: 1,
                verb: "workspace".to_string(),
                payload: Some(json!({ "request": request }).to_string()),
                idempotent,
                priority: 0,
                expires_in_secs: Some(120),
            })
            .await
            .expect("enqueue a raw workspace command");
        let store = CommandStore::new(&worker);
        let outcome = timeout(STEP_TIMEOUT, async {
            loop {
                match store.state_of(&command_id).await.expect("command state") {
                    Some(CommandState::Succeeded) => {
                        let result = store.result_of(&command_id).await.unwrap().unwrap();
                        return match serde_json::from_str::<PullRpcResponse>(&result).unwrap() {
                            PullRpcResponse::Workspace { result } => Ok(result),
                            PullRpcResponse::Error(error) => Err((error.code, error.message)),
                            other => Err(("unexpected".to_string(), format!("{other:?}"))),
                        };
                    }
                    Some(state) if state.is_terminal() => {
                        let detail =
                            store.result_of(&command_id).await.ok().flatten().unwrap_or_default();
                        let parsed: Value = serde_json::from_str(&detail).unwrap_or(Value::Null);
                        return Err((
                            parsed["error"].as_str().unwrap_or(state.as_str()).to_string(),
                            parsed["message"].as_str().unwrap_or(&detail).to_string(),
                        ));
                    }
                    _ => tokio::time::sleep(Duration::from_millis(25)).await,
                }
            }
        })
        .await
        .expect("the raw workspace command finishes");
        worker.close().await;
        self.record(format!("raw workspace {command_id} -> {outcome:?}"));
        outcome
    }

    /// Assert the hosted server's own disk holds nothing of the tenants': the
    /// workspace paths the tenants named do not exist on it, and no file in the
    /// server's data directory carries `marker`.
    fn assert_server_disk_untouched(&self, workspace_paths: &[&str], marker: &str) {
        for path in workspace_paths {
            assert!(
                !Path::new(path).exists(),
                "the hosted server created the tenant-named path {path} on its own disk"
            );
        }
        let mut stack = vec![self.server_dir.path().to_path_buf()];
        while let Some(directory) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    assert!(
                        !String::from_utf8_lossy(&bytes).contains(marker),
                        "the hosted server stored tenant content at {}",
                        path.display()
                    );
                }
            }
        }
        let snapshots = self.server_dir.path().join("agentharborfs-snapshots").join("stores");
        let stores = std::fs::read_dir(&snapshots).map(|entries| entries.count()).unwrap_or(0);
        assert_eq!(
            stores, 0,
            "the hosted server snapshotted a workspace itself"
        );
    }

    async fn finish(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(server) = self.server.take() {
            let _ = timeout(STEP_TIMEOUT, server).await;
        }
        for link in self.links.lock().await.drain() {
            link.1.connection.close(0u32.into(), b"test done");
        }
        for handle in self.server_background.drain(..).chain(self.background.drain(..)) {
            handle.abort();
        }
        let _ = &self.presence;
        self.gateway_db.pool().close().await;
        sqlx::raw_sql(&format!(
            "DROP SCHEMA IF EXISTS {} CASCADE; DROP SCHEMA IF EXISTS {} CASCADE;",
            self.names.schema, self.names.sec_schema
        ))
        .execute(&self.admin)
        .await
        .expect("drop the fixture schemas");
        self.admin.close().await;
        self.fixture.release().await;
    }
}

/// A feature descriptor advertising `name` at 1.0.0, healthy, system-wide,
/// as an executor's `Hello` carries it.
fn advertised_feature(name: &str) -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// A workspace path unique to one test run, which both organizations name.
fn shared_workspace_path(name: &str) -> String {
    format!("/e1-ws-{}/{name}", uniq())
}

fn assert_executor_unavailable(response: &Response, what: &str) {
    assert_eq!(
        response.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{what}: {}",
        response.text
    );
    assert_eq!(
        response.body["code"], "executor_unavailable",
        "{what}: {}",
        response.text
    );
}

// ---------------------------------------------------------------------------
// Task state: loop state, memory, milestone append, context files
// ---------------------------------------------------------------------------

/// A hosted task's `.ah/` state is read and written in the task's workspace on
/// its executor: the SDK loop state, memory (write, append, read, search), the
/// milestone append, the context files (registered at creation, listed,
/// read, written, appended) and a thinking report's persistence path through
/// them. Organization B names the same workspace path and reads none of it;
/// B's credentials on A's task answer exactly as a missing task; with A's
/// executor disconnected every route answers `503 executor_unavailable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_task_state_is_served_from_the_tasks_executor() {
    let cell = Cell::new("task-state").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("task");
    // A milestone file in A's workspace, which the milestone append extends.
    let a_workspace = a.on_disk(&workspace);
    std::fs::create_dir_all(&a_workspace).expect("A's workspace on its executor");
    std::fs::write(
        a_workspace.join("plan.milestones.org"),
        "* Plan\n** M1: first\n   - [ ] do it\n",
    )
    .expect("a milestone file");
    std::fs::create_dir_all(b.on_disk(&workspace)).expect("B's workspace on its executor");
    let backlog = format!("{workspace}/.ah/backlog.md");
    let (task_a, _) = cell
        .create_task(
            a,
            &workspace,
            json!({"taskContextFiles": [{
                "name": "backlog",
                "path": backlog,
                "purpose": "the curated backlog",
                "editable": true,
                "appendOnly": false
            }]}),
        )
        .await;
    let (task_b, _) = cell.create_task(b, &workspace, json!({})).await;
    let sdk_a = cell.sdk_token(a, &task_a);
    let sdk_b = cell.sdk_token(b, &task_b);

    // Loop state: written, read back, compare-and-set by ETag.
    let written = cell
        .send(
            reqwest::Method::PUT,
            &format!("/api/v1/tasks/{task_a}/loop-state"),
            Auth::Sdk(&sdk_a),
            Some(json!({"phase": "e1-secret-loop-phase", "iteration": 3})),
            &[("If-Match", "*")],
        )
        .await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.text);
    let etag = written.body["etag"].as_str().expect("loop-state etag").to_string();
    let on_disk: Value = serde_json::from_slice(
        &std::fs::read(a_workspace.join(".ah/loop-state/loop-state.json"))
            .expect("the loop state is on A's executor"),
    )
    .unwrap();
    assert_eq!(on_disk["phase"], "e1-secret-loop-phase");
    let read = cell
        .get(
            &format!("/api/v1/tasks/{task_a}/loop-state"),
            Auth::Sdk(&sdk_a),
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    assert_eq!(read.body["stateJson"]["iteration"], 3, "{}", read.text);
    let stale = cell
        .send(
            reqwest::Method::PUT,
            &format!("/api/v1/tasks/{task_a}/loop-state"),
            Auth::Sdk(&sdk_a),
            Some(json!({"phase": "lost update"})),
            &[("If-Match", "\"not-the-current-etag\"")],
        )
        .await;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.text
    );
    let current = cell
        .send(
            reqwest::Method::PUT,
            &format!("/api/v1/tasks/{task_a}/loop-state"),
            Auth::Sdk(&sdk_a),
            Some(json!({"phase": "e1-secret-loop-phase", "iteration": 4})),
            &[("If-Match", etag.as_str())],
        )
        .await;
    assert_eq!(current.status, StatusCode::OK, "{}", current.text);

    // Memory: write, append, read, search, on A's executor.
    let memory = format!("/api/v1/tasks/{task_a}/memory/notes.md");
    let wrote = cell
        .put(
            &memory,
            Auth::Sdk(&sdk_a),
            json!({"content": "e1-secret-memory\n"}),
        )
        .await;
    assert_eq!(wrote.status, StatusCode::OK, "{}", wrote.text);
    let appended = cell
        .post(
            &format!("{memory}/append"),
            Auth::Sdk(&sdk_a),
            json!({"entry": "second line\n"}),
        )
        .await;
    assert_eq!(appended.status, StatusCode::OK, "{}", appended.text);
    assert_eq!(
        std::fs::read_to_string(a_workspace.join(".ah/memory/notes.md")).unwrap(),
        "e1-secret-memory\nsecond line\n"
    );
    let read = cell.get(&memory, Auth::Sdk(&sdk_a)).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    assert_eq!(read.body["content"], "e1-secret-memory\nsecond line\n");
    let found = cell
        .post(
            &format!("/api/v1/tasks/{task_a}/memory/search"),
            Auth::Sdk(&sdk_a),
            json!({"query": "SECOND"}),
        )
        .await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.text);
    assert_eq!(
        found.body["results"][0]["filename"], "notes.md",
        "{}",
        found.text
    );

    // The milestone append rewrites the milestone file on A's executor.
    let milestone = cell
        .post(
            &format!("/api/v1/tasks/{task_a}/milestones/append"),
            Auth::Sdk(&sdk_a),
            json!({"milestoneId": "M1", "type": "manager_note", "payload": {"note": "e1"}}),
        )
        .await;
    assert_eq!(milestone.status, StatusCode::OK, "{}", milestone.text);
    assert_eq!(
        milestone.body["file"], "plan.milestones.org",
        "{}",
        milestone.text
    );
    let plan = std::fs::read_to_string(a_workspace.join("plan.milestones.org")).unwrap();
    assert!(plan.contains("*** SDK Entry"), "{plan}");

    // Context files: the registered backlog and an auto-discovered file.
    std::fs::write(a_workspace.join(".ah/observations.md"), "seen\n").unwrap();
    let listed = cell
        .get(
            &format!("/api/v1/tasks/{task_a}/context-files"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
    let names: Vec<&str> = listed.body["files"]
        .as_array()
        .expect("files")
        .iter()
        .filter_map(|file| file["name"].as_str())
        .collect();
    assert!(
        names.contains(&"backlog") && names.contains(&"observations"),
        "{names:?}"
    );
    let put = cell
        .client
        .put(format!(
            "{}/api/v1/tasks/{task_a}/context-files/backlog",
            cell.base()
        ))
        .header("host", "agent-harbor.com")
        .header(reqwest::header::AUTHORIZATION, &a.bearer)
        .header("X-AH-Tenant", &a.org_id)
        .header("X-AH-Team", &a.team_id)
        .body("1. e1-secret-backlog\n")
        .send()
        .await
        .expect("PUT the backlog");
    assert_eq!(put.status(), StatusCode::OK);
    let appended = cell
        .post(
            &format!("/api/v1/tasks/{task_a}/context-files/backlog/append"),
            Auth::Member(a),
            json!({"text": "2. appended\n"}),
        )
        .await;
    assert_eq!(appended.status, StatusCode::OK, "{}", appended.text);
    assert_eq!(
        std::fs::read_to_string(a_workspace.join(".ah/backlog.md")).unwrap(),
        "1. e1-secret-backlog\n2. appended\n"
    );
    let got = cell
        .get(
            &format!("/api/v1/tasks/{task_a}/context-files/backlog"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.text);
    assert_eq!(got.text, "1. e1-secret-backlog\n2. appended\n");
    assert!(got.headers.contains_key("etag"));

    // Org B names the same workspace path: its own workspace, without A's files.
    let b_memory = cell
        .get(
            &format!("/api/v1/tasks/{task_b}/memory/notes.md"),
            Auth::Sdk(&sdk_b),
        )
        .await;
    assert_eq!(b_memory.status, StatusCode::NOT_FOUND, "{}", b_memory.text);
    let b_state = cell
        .get(
            &format!("/api/v1/tasks/{task_b}/loop-state"),
            Auth::Sdk(&sdk_b),
        )
        .await;
    assert_eq!(b_state.status, StatusCode::OK, "{}", b_state.text);
    assert_eq!(b_state.body["stateJson"], json!({}), "{}", b_state.text);
    let b_files = cell
        .get(
            &format!("/api/v1/tasks/{task_b}/context-files"),
            Auth::Member(b),
        )
        .await;
    assert_eq!(b_files.status, StatusCode::OK, "{}", b_files.text);
    assert_eq!(b_files.body["files"], json!([]), "{}", b_files.text);
    assert!(!b.on_disk(&workspace).join(".ah/memory").exists());

    // B's credentials on A's task answer exactly as a task that does not exist.
    let missing = uuid::Uuid::new_v4().to_string();
    for (path, of_a, of_missing) in [
        (
            "context-files",
            format!("/api/v1/tasks/{task_a}/context-files"),
            format!("/api/v1/tasks/{missing}/context-files"),
        ),
        (
            "milestones",
            format!("/api/v1/tasks/{task_a}/milestones"),
            format!("/api/v1/tasks/{missing}/milestones"),
        ),
    ] {
        let cross = cell.get(&of_a, Auth::Member(b)).await;
        let absent = cell.get(&of_missing, Auth::Member(b)).await;
        assert_eq!(
            cross.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            cross.text
        );
        assert_eq!(
            cross.text.replace(&task_a, "<task>"),
            absent.text.replace(&missing, "<task>"),
            "{path}: another organization's task answers as a missing one"
        );
    }
    let cross_sdk = cell
        .get(
            &format!("/api/v1/tasks/{task_a}/memory/notes.md"),
            Auth::Sdk(&sdk_b),
        )
        .await;
    assert!(
        matches!(
            cross_sdk.status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ),
        "B's SDK token never reads A's task: {}",
        cross_sdk.text
    );
    assert!(!cross_sdk.text.contains("e1-secret"), "{}", cross_sdk.text);

    // With A's executor gone, A's task state answers 503, never the server's disk.
    cell.disconnect(a).await;
    for (route, response) in [
        (
            "loop-state",
            cell.get(
                &format!("/api/v1/tasks/{task_a}/loop-state"),
                Auth::Sdk(&sdk_a),
            )
            .await,
        ),
        ("memory", cell.get(&memory, Auth::Sdk(&sdk_a)).await),
        (
            "context-files",
            cell.get(
                &format!("/api/v1/tasks/{task_a}/context-files"),
                Auth::Member(a),
            )
            .await,
        ),
    ] {
        assert_executor_unavailable(&response, route);
    }

    cell.assert_server_disk_untouched(&[&workspace], "e1-secret");
    cell.finish().await;
}

// ---------------------------------------------------------------------------
// The task graph: P1's graph-node flow through PUT /graph
// ---------------------------------------------------------------------------

/// `PUT /graph` on a hosted task stores the graph on the task's executor and
/// admits its ready node as a sub-session placed on the task's fleet (the
/// task's executor); `GET /graph` reads it back from there. The graph file is
/// never on the server, and B's token on A's graph is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_task_graph_nodes_are_placed_and_the_graph_lives_on_the_executor() {
    let cell = Cell::new("graph").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("graph");
    std::fs::create_dir_all(a.on_disk(&workspace)).unwrap();
    let (task_a, _) = cell.create_task(a, &workspace, json!({})).await;
    let (task_b, _) = cell.create_task(b, &workspace, json!({})).await;
    let sdk_a = cell.sdk_token(a, &task_a);
    let sdk_b = cell.sdk_token(b, &task_b);
    let graph = json!({
        "nodes": [{
            "id": "e1-secret-node",
            "role": "implementation",
            "prompt": "implement the e1 node",
        }]
    });
    let put = cell
        .put(
            &format!("/api/v1/tasks/{task_a}/graph"),
            Auth::Sdk(&sdk_a),
            graph,
        )
        .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    let node = &put.body["nodes"][0];
    assert_eq!(node["id"], "e1-secret-node", "{}", put.text);
    let node_session = node["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("the ready node was admitted as a session: {}", put.text))
        .to_string();
    assert_eq!(
        cell.placement(&node_session).await.as_deref(),
        Some(a.executor_id.as_str()),
        "the node is placed on the task's executor"
    );
    cell.wait_run(a, &node_session).await;
    assert!(!cell.ran(b, &node_session).await);
    let stored = std::fs::read_to_string(a.on_disk(&workspace).join(".ah/graph/graph.json"))
        .expect("the graph is stored on A's executor");
    assert!(stored.contains("e1-secret-node"), "{stored}");
    let read = cell.get(&format!("/api/v1/tasks/{task_a}/graph"), Auth::Sdk(&sdk_a)).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    assert_eq!(read.body["graph"]["nodes"][0]["id"], "e1-secret-node");
    let b_graph = cell.get(&format!("/api/v1/tasks/{task_b}/graph"), Auth::Sdk(&sdk_b)).await;
    assert_eq!(b_graph.status, StatusCode::OK, "{}", b_graph.text);
    assert!(!b_graph.text.contains("e1-secret-node"), "{}", b_graph.text);
    let cross = cell.get(&format!("/api/v1/tasks/{task_a}/graph"), Auth::Sdk(&sdk_b)).await;
    assert!(
        matches!(cross.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{}",
        cross.text
    );
    cell.disconnect(a).await;
    let offline = cell.get(&format!("/api/v1/tasks/{task_a}/graph"), Auth::Sdk(&sdk_a)).await;
    assert_executor_unavailable(&offline, "graph");
    cell.assert_server_disk_untouched(&[&workspace], "e1-secret");
    cell.finish().await;
}

// ---------------------------------------------------------------------------
// Workspace inspection: task diff, milestones, resolve-path, the editor stash
// ---------------------------------------------------------------------------

fn git(directory: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "E1")
        .env("GIT_AUTHOR_EMAIL", "e1@example.test")
        .env("GIT_COMMITTER_NAME", "E1")
        .env("GIT_COMMITTER_EMAIL", "e1@example.test")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The workspace-reading routes run on the task's or session's executor: the
/// task diff (git in the executor's workspace), the milestones, a path
/// resolved against the session's workspace index, and the editor stash
/// (stored below `.ah/` on the executor). Cross-organization requests answer
/// as missing; an offline executor answers 503.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_workspace_inspection_runs_on_the_executor() {
    let cell = Cell::new("inspection").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("inspect");
    let a_workspace = a.on_disk(&workspace);
    std::fs::create_dir_all(a_workspace.join("src")).unwrap();
    git(&a_workspace, &["init", "-q"]);
    std::fs::write(a_workspace.join("src/lib.rs"), "pub fn e1() {}\n").unwrap();
    git(&a_workspace, &["add", "."]);
    git(&a_workspace, &["commit", "-q", "-m", "base"]);
    std::fs::write(
        a_workspace.join("src/lib.rs"),
        "pub fn e1() { /* e1-secret-edit */ }\n",
    )
    .unwrap();
    std::fs::write(
        a_workspace.join("plan.milestones.org"),
        "#+TITLE: E1 plan\n* Plan\n** M1: inspect\n   - [X] done\n",
    )
    .unwrap();
    let (task_a, session_a) = cell.create_task(a, &workspace, json!({})).await;
    let (task_b, _) = cell.create_task(b, &workspace, json!({})).await;

    let diff = cell.get(&format!("/api/v1/tasks/{task_a}/diff"), Auth::Member(a)).await;
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.text);
    assert!(diff.text.contains("e1-secret-edit"), "{}", diff.text);
    let milestones = cell
        .get(
            &format!("/api/v1/tasks/{task_a}/milestones"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(milestones.status, StatusCode::OK, "{}", milestones.text);
    assert!(
        milestones.text.contains("plan.milestones.org"),
        "{}",
        milestones.text
    );
    let resolved = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/resolve-path"),
            Auth::Member(a),
            json!({"token": "lib.rs"}),
        )
        .await;
    assert_eq!(resolved.status, StatusCode::OK, "{}", resolved.text);
    assert!(resolved.text.contains("src/lib.rs"), "{}", resolved.text);
    let stashed = cell
        .client
        .post(format!(
            "{}/api/v1/sessions/{task_a}/stash?path=src/lib.rs&editor_pid=4242",
            cell.base()
        ))
        .header("host", "agent-harbor.com")
        .header(reqwest::header::AUTHORIZATION, &a.bearer)
        .header("X-AH-Tenant", &a.org_id)
        .header("X-AH-Team", &a.team_id)
        .body("e1-secret-dirty-buffer")
        .send()
        .await
        .expect("stash a buffer");
    let stash_status = stashed.status();
    let stash_text = stashed.text().await.unwrap_or_default();
    cell.record(format!("stash -> {stash_status} {stash_text}"));
    assert_eq!(stash_status, StatusCode::CREATED, "{stash_text}");
    let stash_file = a_workspace.join(format!(".ah/stash/{task_a}/lib.rs/4242.buf"));
    assert_eq!(
        std::fs::read_to_string(&stash_file).unwrap(),
        "e1-secret-dirty-buffer"
    );
    let fetched = cell
        .get(
            &format!("/api/v1/sessions/{task_a}/stash?path=src/lib.rs&editor_pid=4242"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text);
    assert_eq!(fetched.text, "e1-secret-dirty-buffer");

    // B's own task names the same path: B's workspace is not a git checkout.
    let b_diff = cell.get(&format!("/api/v1/tasks/{task_b}/diff"), Auth::Member(b)).await;
    assert!(!b_diff.text.contains("e1-secret"), "{}", b_diff.text);
    let missing = uuid::Uuid::new_v4().to_string();
    let cross = cell.get(&format!("/api/v1/tasks/{task_a}/diff"), Auth::Member(b)).await;
    let absent = cell.get(&format!("/api/v1/tasks/{missing}/diff"), Auth::Member(b)).await;
    assert_eq!(cross.status, StatusCode::NOT_FOUND, "{}", cross.text);
    assert_eq!(
        cross.text.replace(&task_a, "<task>"),
        absent.text.replace(&missing, "<task>")
    );
    let cross = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/resolve-path"),
            Auth::Member(b),
            json!({"token": "lib.rs"}),
        )
        .await;
    assert_eq!(cross.status, StatusCode::NOT_FOUND, "{}", cross.text);

    cell.disconnect(a).await;
    assert_executor_unavailable(
        &cell.get(&format!("/api/v1/tasks/{task_a}/diff"), Auth::Member(a)).await,
        "task diff",
    );
    assert_executor_unavailable(
        &cell
            .get(
                &format!("/api/v1/tasks/{task_a}/milestones"),
                Auth::Member(a),
            )
            .await,
        "milestones",
    );
    cell.assert_server_disk_untouched(&[&workspace], "e1-secret");
    cell.finish().await;
}

/// Review of Batch K2c-1, owner decision D8 (Executor-Enrollment §3.1.1,
/// §6.3): a hosted session ends when it is deleted, not when its agent run
/// does. After its run completed (its placement `succeeded`) the server sends
/// no `EndSession`, and its post-run surfaces are still served from its
/// executor. `DELETE /api/v1/sessions/{id}` (the request path, in the
/// organization's signed transaction under forced row-level security)
/// enqueues exactly one `EndSession` with the delete, and the gateway delivers
/// it to the session's executor, fenced like the session's other commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hosted_session_ends_on_its_executor_when_deleted_not_when_its_run_ends() {
    let cell = Cell::new("end-session").await;
    let a = &cell.a;
    let workspace = shared_workspace_path("end-session");
    let a_workspace = a.on_disk(&workspace);
    std::fs::create_dir_all(&a_workspace).unwrap();
    git(&a_workspace, &["init", "-q"]);
    std::fs::write(a_workspace.join("notes.txt"), "base\n").unwrap();
    git(&a_workspace, &["add", "."]);
    git(&a_workspace, &["commit", "-q", "-m", "base"]);
    std::fs::write(a_workspace.join("notes.txt"), "base\nk2c-post-run-edit\n").unwrap();
    let (task, session) = cell.create_task(a, &workspace, json!({})).await;
    let command_id = ah_local_db::end_session_command_id(&session);
    let end_commands = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT executor_id, state FROM public.commands WHERE command_id = $1",
        )
        .bind(&command_id)
        .fetch_all(&cell.admin)
        .await
        .expect("read the session's EndSession")
    };

    // The run completes: the placement is finished, the session is not.
    cell.finish_run(a, &session, 0).await;
    cell.wait_assignment(&session, "succeeded").await;
    let diff = cell.get(&format!("/api/v1/tasks/{task}/diff"), Auth::Member(a)).await;
    cell.record(format!("post-run diff: {} {}", diff.status, diff.text));
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.text);
    assert!(diff.text.contains("k2c-post-run-edit"), "{}", diff.text);
    // Give a wrongly emitted EndSession time to be enqueued and delivered.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        end_commands().await.is_empty(),
        "a completed run does not end its session"
    );
    assert!(a.ended.lock().await.is_empty());
    let diff = cell.get(&format!("/api/v1/tasks/{task}/diff"), Auth::Member(a)).await;
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.text);

    // Deleting the session ends it on its executor, once.
    let deleted = cell
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/sessions/{session}"),
            Auth::Member(a),
            None,
            &[],
        )
        .await;
    cell.record(format!("delete: {} {}", deleted.status, deleted.text));
    assert!(deleted.status.is_success(), "{}", deleted.text);
    assert_eq!(
        cell.placement(&session).await,
        None,
        "the placement went with the row"
    );
    let ended = a.ended.clone();
    let session_for_check = session.clone();
    timeout(STEP_TIMEOUT, async {
        loop {
            if ended.lock().await.contains(&session_for_check) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the executor is told the deleted session ended");
    timeout(STEP_TIMEOUT, async {
        loop {
            if end_commands().await.iter().any(|(_, state)| state == "succeeded") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the EndSession completes");
    let rows = end_commands().await;
    cell.record(format!("EndSession commands: {rows:?}"));
    assert_eq!(
        rows,
        vec![(a.executor_id.clone(), "succeeded".to_string())],
        "exactly one, addressed to the session's executor"
    );
    assert_eq!(*a.ended.lock().await, vec![session.clone()]);
    cell.finish().await;
}

// ---------------------------------------------------------------------------
// Snapshots, seek, and a branch on the parent's executor
// ---------------------------------------------------------------------------

/// A hosted session's snapshot, moment and checkpoint are taken on its
/// executor, which holds them; the server keeps the registry entry. The
/// timeline lists them, the manifest and a blob are served from the executor
/// (a blob only from a snapshot that contains it), a seek view is
/// materialized beside the workspace on the executor, and a branch forks the
/// parent's workspace at the snapshot ON THE PARENT'S EXECUTOR and runs there.
/// Another organization reads none of it; an offline executor answers 503.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_snapshots_seek_and_branches_run_on_the_parents_executor() {
    let cell = Cell::new("snapshots").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("snap");
    let a_workspace = a.on_disk(&workspace);
    std::fs::create_dir_all(&a_workspace).unwrap();
    std::fs::write(a_workspace.join("state.txt"), "e1-secret-at-snapshot\n").unwrap();
    let (_task_a, session_a) = cell.create_task(a, &workspace, json!({})).await;
    let (_task_b, session_b) = cell.create_task(b, &workspace, json!({})).await;

    let snapshot = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/fs-snapshots"),
            Auth::Member(a),
            json!({"label": "e1 snapshot"}),
        )
        .await;
    assert_eq!(snapshot.status, StatusCode::CREATED, "{}", snapshot.text);
    let snapshot_id = snapshot.body["id"].as_str().expect("snapshot id").to_string();
    let moment = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/moments"),
            Auth::Member(a),
            json!({"label": "e1 moment"}),
        )
        .await;
    assert_eq!(moment.status, StatusCode::CREATED, "{}", moment.text);
    let checkpoint = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/checkpoint"),
            Auth::Member(a),
            json!({"message": "e1 checkpoint"}),
        )
        .await;
    assert_eq!(
        checkpoint.status,
        StatusCode::CREATED,
        "{}",
        checkpoint.text
    );
    // The workspace moves on after the snapshot.
    std::fs::write(a_workspace.join("state.txt"), "after the snapshot\n").unwrap();

    let timeline = cell
        .get(
            &format!("/api/v1/sessions/{session_a}/fs-snapshots"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(timeline.status, StatusCode::OK, "{}", timeline.text);
    assert_eq!(timeline.body["total"], 3, "{}", timeline.text);
    let registry: Vec<String> = sqlx::query_scalar(
        "SELECT provider FROM public.fs_snapshots WHERE session_id = $1 ORDER BY id",
    )
    .bind(&session_a)
    .fetch_all(&cell.admin)
    .await
    .unwrap();
    assert_eq!(
        registry,
        vec!["agentharborfs-executor"; 3],
        "registry entries only"
    );
    assert!(
        a.disk.path().join(".executor-snapshots").exists(),
        "the snapshot store is on A's executor"
    );

    let manifest = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{snapshot_id}/manifest"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(manifest.status, StatusCode::OK, "{}", manifest.text);
    let entry = manifest.body["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "state.txt")
        .cloned()
        .unwrap_or_else(|| panic!("state.txt is in the manifest: {}", manifest.text));
    let hash = entry["hash"].as_str().expect("blob hash").to_string();
    let blob = cell
        .get(
            &format!(
                "/api/v1/agentharborfs/blobs/{}/{hash}?snapshot={snapshot_id}",
                manifest.body["algorithm"].as_str().unwrap_or("b3")
            ),
            Auth::Member(a),
        )
        .await;
    assert_eq!(blob.status, StatusCode::OK, "{}", blob.text);
    assert_eq!(blob.text, "e1-secret-at-snapshot\n");

    let seek = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/seek"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id}),
        )
        .await;
    assert_eq!(seek.status, StatusCode::OK, "{}", seek.text);
    let mount = PathBuf::from(seek.body["mountPath"].as_str().expect("seek mount"));
    assert!(
        mount.starts_with(dunce::canonicalize(a.disk.path()).unwrap()),
        "{mount:?}"
    );
    assert_eq!(
        std::fs::read_to_string(mount.join("state.txt")).unwrap(),
        "e1-secret-at-snapshot\n"
    );

    // A branch at the snapshot runs on A's executor, in a fork of the snapshot.
    let branch = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/branch"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id, "name": "e1-branch"}),
        )
        .await;
    assert_eq!(branch.status, StatusCode::CREATED, "{}", branch.text);
    let child = branch.body["id"].as_str().expect("child session").to_string();
    assert_eq!(
        cell.placement(&child).await.as_deref(),
        Some(a.executor_id.as_str()),
        "the branch is placed on its parent's executor"
    );
    let run = cell.wait_run(a, &child).await;
    assert!(!cell.ran(b, &child).await);
    let fork = PathBuf::from(run.cwd.expect("the branch runs in its fork"));
    assert_eq!(
        std::fs::read_to_string(fork.join("state.txt")).unwrap(),
        "e1-secret-at-snapshot\n",
        "the fork holds the snapshot, not the parent's later workspace"
    );
    assert_eq!(branch.body["workspaceMount"], json!(fork.to_string_lossy()));

    // Another organization: answered exactly as a missing snapshot / session.
    let missing = format!("{snapshot_id}0");
    let cross = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{snapshot_id}/manifest"),
            Auth::Member(b),
        )
        .await;
    let absent = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{missing}/manifest"),
            Auth::Member(b),
        )
        .await;
    assert_eq!(
        cross.status, absent.status,
        "{} | {}",
        cross.text, absent.text
    );
    assert_eq!(
        cross.text.replace(&snapshot_id, "<id>"),
        absent.text.replace(&missing, "<id>")
    );
    assert!(!cross.text.contains("state.txt"));
    let cross_blob = cell
        .get(
            &format!("/api/v1/agentharborfs/blobs/b3/{hash}?snapshot={snapshot_id}"),
            Auth::Member(b),
        )
        .await;
    assert!(
        !cross_blob.text.contains("e1-secret"),
        "{}",
        cross_blob.text
    );
    assert_ne!(cross_blob.status, StatusCode::OK);
    for route in ["seek", "branch"] {
        let cross = cell
            .post(
                &format!("/api/v1/sessions/{session_a}/{route}"),
                Auth::Member(b),
                json!({"snapshotId": snapshot_id}),
            )
            .await;
        assert_eq!(
            cross.status,
            StatusCode::NOT_FOUND,
            "{route}: {}",
            cross.text
        );
    }
    let b_timeline = cell
        .get(
            &format!("/api/v1/sessions/{session_b}/fs-snapshots"),
            Auth::Member(b),
        )
        .await;
    assert_eq!(b_timeline.body["total"], 0, "{}", b_timeline.text);

    cell.disconnect(a).await;
    let offline = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/fs-snapshots"),
            Auth::Member(a),
            json!({"label": "offline"}),
        )
        .await;
    assert_executor_unavailable(&offline, "fs-snapshot");
    let offline = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{snapshot_id}/manifest"),
            Auth::Member(a),
        )
        .await;
    assert_executor_unavailable(&offline, "manifest");
    let offline = cell
        .post(
            &format!("/api/v1/sessions/{session_a}/branch"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id}),
        )
        .await;
    assert_executor_unavailable(&offline, "branch");
    cell.assert_server_disk_untouched(&[&workspace], "e1-secret");
    cell.finish().await;
}

// ---------------------------------------------------------------------------
// Confinement on the executor
// ---------------------------------------------------------------------------

/// The executor refuses a path that escapes the workspace, whatever the
/// server sends: an absolute path, `..`, a drive prefix, a write outside
/// `.ah/`, a relative root, and (where the platform lets a test make one) a
/// link that leads out of the workspace. Sent raw through the durable command
/// queue to the executor, as the server would send them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_executor_confines_every_workspace_path_below_the_workspace() {
    let cell = Cell::new("confinement").await;
    let a = &cell.a;
    let workspace = shared_workspace_path("confine");
    let a_workspace = a.on_disk(&workspace);
    std::fs::create_dir_all(a_workspace.join(".ah")).unwrap();
    let outside = a.on_disk(&workspace).parent().unwrap().join("outside.txt");
    std::fs::write(&outside, "e1-outside").unwrap();
    let (_task, session) = cell.create_task(a, &workspace, json!({})).await;
    let write = |path: &str| WorkspaceOp::Write {
        path: path.to_string(),
        bytes_b64: B64.encode(b"escaped"),
        append: false,
        expect: None,
        max_bytes: 1024,
    };
    let read = |path: &str| WorkspaceOp::Read {
        scope: WorkspaceScope::Workspace,
        path: path.to_string(),
        max_bytes: 1024,
    };
    for path in [
        "../outside.txt",
        ".ah/../../outside.txt",
        "/etc/passwd",
        "C:/Windows/win.ini",
        ".ah\\..\\..\\outside.txt",
    ] {
        let refused = cell.raw_workspace(a, &session, &workspace, read(path)).await;
        assert_eq!(
            refused.as_ref().err().map(|(code, _)| code.as_str()),
            Some("path_refused"),
            "{path}: {refused:?}"
        );
        let refused = cell.raw_workspace(a, &session, &workspace, write(path)).await;
        assert_eq!(
            refused.as_ref().err().map(|(code, _)| code.as_str()),
            Some("path_refused"),
            "{path}: {refused:?}"
        );
    }
    let outside_state = cell.raw_workspace(a, &session, &workspace, write("src/x.rs")).await;
    assert_eq!(
        outside_state.as_ref().err().map(|(code, _)| code.as_str()),
        Some("path_refused"),
        "a write outside .ah/: {outside_state:?}"
    );
    let relative_root = cell.raw_workspace(a, &session, "relative/root", read("x")).await;
    assert!(relative_root.is_err(), "{relative_root:?}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "e1-outside");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.parent().unwrap(), a_workspace.join(".ah/escape"))
            .unwrap();
        let refused = cell
            .raw_workspace(a, &session, &workspace, write(".ah/escape/outside.txt"))
            .await;
        assert_eq!(
            refused.as_ref().err().map(|(code, _)| code.as_str()),
            Some("path_refused"),
            "a write through a link out: {refused:?}"
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "e1-outside");
    }
    let allowed = cell.raw_workspace(a, &session, &workspace, write(".ah/inside.txt")).await;
    assert!(allowed.is_ok(), "{allowed:?}");
    assert_eq!(
        std::fs::read_to_string(a_workspace.join(".ah/inside.txt")).unwrap(),
        "escaped"
    );
    cell.finish().await;
}

/// Whether any file below `dir`, other than `except`, holds `needle`.
fn bytes_copied_below(dir: &Path, needle: &[u8], except: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(file_type) if file_type.is_symlink() => false,
            Ok(file_type) if file_type.is_dir() => bytes_copied_below(&path, needle, except),
            Ok(_) => path != except && std::fs::read(&path).is_ok_and(|bytes| bytes == needle),
            Err(_) => false,
        }
    })
}

/// The daemon-directory attack, end to end: a member creates a hosted task
/// whose workspace is the executor daemon's own state directory (where its
/// SVID private key is), or a directory containing it, and asks for a session
/// snapshot, whose manifest and blobs would be every file in it. The executor
/// refuses; the server answers the refusal; no snapshot is registered or
/// stored, and the key is copied nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_executor_never_serves_its_own_directories_as_a_workspace() {
    let cell = Cell::new("daemon-dirs").await;
    let a = &cell.a;
    let key = a.disk.path().join(DAEMON_STATE_DIR).join("enrollment").join("identity.key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, "e1-svid-private-key").unwrap();
    let daemon_root = format!("/{DAEMON_STATE_DIR}");
    for root in [
        daemon_root.clone(),
        format!("{daemon_root}/enrollment"),
        "/".to_string(),
    ] {
        let (_task, session) = cell.create_task(a, &root, json!({})).await;
        let snapshot = cell
            .post(
                &format!("/api/v1/sessions/{session}/fs-snapshots"),
                Auth::Member(a),
                json!({"label": "e1 attack"}),
            )
            .await;
        assert_eq!(
            snapshot.status,
            StatusCode::BAD_REQUEST,
            "{root}: {}",
            snapshot.text
        );
        assert!(
            snapshot.text.contains("refused"),
            "{root}: the refusal says so: {}",
            snapshot.text
        );
        let read = cell
            .raw_workspace(
                a,
                &session,
                &root,
                WorkspaceOp::Read {
                    scope: WorkspaceScope::Workspace,
                    path: "enrollment/identity.key".to_string(),
                    max_bytes: 1024,
                },
            )
            .await;
        assert_eq!(
            read.as_ref().err().map(|(code, _)| code.as_str()),
            Some("path_refused"),
            "{root}: {read:?}"
        );
        let registered: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM public.fs_snapshots WHERE session_id = $1")
                .bind(&session)
                .fetch_one(&cell.admin)
                .await
                .unwrap();
        assert_eq!(registered, 0, "{root}: no snapshot is registered");
    }
    assert!(
        !bytes_copied_below(a.disk.path(), b"e1-svid-private-key", &key),
        "the SVID key was copied on the executor"
    );
    cell.finish().await;
}

/// Make `link` a directory link to `target`: a symbolic link on Unix, a
/// junction (which needs no privilege) on Windows.
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("dir link");
    #[cfg(windows)]
    {
        use ah_process_output::ReliableOutput;
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .reliable_output()
            .expect("run mklink");
        assert!(
            made.status.success(),
            "mklink /J: {}",
            String::from_utf8_lossy(&made.stderr)
        );
    }
}

/// The production path that runs a workspace operation as the session
/// identity: the real `ah server workspace-op` helper, here without an
/// identity switch (that needs a second account). The operation runs in the
/// helper, under the same rules: the daemon refuses its own directories (and a
/// link to one) before the helper starts, the helper refuses a link to one
/// when asked directly, and a seek through a planted link is refused there
/// too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_operations_run_in_the_helper_under_the_same_rules() {
    let outer = tempfile::tempdir().unwrap();
    let base = dunce::canonicalize(outer.path()).unwrap();
    let workspace = base.join("workspace");
    let daemon = base.join(DAEMON_STATE_DIR);
    std::fs::create_dir_all(workspace.join(".ah")).unwrap();
    std::fs::create_dir_all(&daemon).unwrap();
    std::fs::write(daemon.join("identity.key"), "e1-svid-private-key").unwrap();
    let state =
        ExecutorWorkspaceState::new(WorkspaceRootPolicy::new([base.clone()], [daemon.clone()]))
            .with_identity(IdentityMode::Helper {
                program: PathBuf::from(env!("CARGO_BIN_EXE_ah")),
            })
            .with_snapshot_root(base.join("snapshots"));
    let root = workspace.to_string_lossy().into_owned();

    serve(
        &state,
        "s",
        &root,
        WorkspaceOp::Write {
            path: ".ah/notes.md".to_string(),
            bytes_b64: B64.encode(b"through the helper"),
            append: false,
            expect: None,
            max_bytes: 1024,
        },
    )
    .await
    .expect("a write through the helper");
    assert_eq!(
        std::fs::read(workspace.join(".ah/notes.md")).unwrap(),
        b"through the helper"
    );
    let read = serve(
        &state,
        "s",
        &root,
        WorkspaceOp::Read {
            scope: WorkspaceScope::TaskState,
            path: ".ah/notes.md".to_string(),
            max_bytes: 1024,
        },
    )
    .await
    .expect("a read through the helper");
    let WorkspaceResult::File { bytes_b64, .. } = read else {
        panic!("a read answers a file: {read:?}");
    };
    assert_eq!(B64.decode(bytes_b64).unwrap(), b"through the helper");
    let WorkspaceResult::Json { body_json } = serve(
        &state,
        "s",
        &root,
        WorkspaceOp::SnapshotCreate { name: None },
    )
    .await
    .expect("a snapshot through the helper") else {
        panic!("a snapshot answers JSON");
    };
    let snapshot: Value = serde_json::from_str(&body_json).unwrap();
    let snapshot_id = snapshot["id"].as_str().expect("snapshot id").to_string();
    assert!(base.join("snapshots").exists(), "the helper's store");

    let refused = serve(
        &state,
        "s",
        &daemon.to_string_lossy(),
        WorkspaceOp::SnapshotCreate { name: None },
    )
    .await
    .expect_err("the daemon's directory is refused");
    assert_eq!(refused.code, "path_refused", "{refused:?}");
    let link = base.join("innocent-looking");
    link_directory(&daemon, &link);
    let read_key = WorkspaceOp::Read {
        scope: WorkspaceScope::Workspace,
        path: "identity.key".to_string(),
        max_bytes: 1024,
    };
    let refused = serve(&state, "s", &link.to_string_lossy(), read_key.clone())
        .await
        .expect_err("a link to the daemon's directory is refused");
    assert_eq!(refused.code, "path_refused", "{refused:?}");
    // The helper checks the root itself, as the identity it runs as: asked
    // directly (as if a link were swapped in after the daemon's check), it
    // refuses the link too.
    let request = WorkspaceOpRequest {
        session_id: "s".to_string(),
        root: link.to_string_lossy().into_owned(),
        op: read_key,
        policy: WorkspaceRootPolicy::new([base.clone()], [daemon.clone()]),
        snapshot_root: Some(base.join("snapshots")),
    };
    let mut helper = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["--log-file", NULL_DEVICE, "server", "workspace-op"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start the helper");
    helper
        .stdin
        .take()
        .expect("helper stdin")
        .write_all(&serde_json::to_vec(&request).unwrap())
        .expect("send the request");
    let output = helper.reliable_wait_with_output().expect("helper output");
    let reply = String::from_utf8_lossy(&output.stdout);
    let reply: WorkspaceOpReply = serde_json::from_str(
        reply.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default(),
    )
    .unwrap_or_else(|err| {
        panic!(
            "the helper answers ({err}): {reply}; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    match reply {
        WorkspaceOpReply::Err(err) => assert_eq!(err.code, "path_refused", "{err:?}"),
        WorkspaceOpReply::Ok(result) => {
            panic!("the helper followed a link to the daemon's directory: {result:?}")
        }
    }

    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    link_directory(&elsewhere, &base.join(".ah-session-seek"));
    let refused = serve(
        &state,
        "s",
        &root,
        WorkspaceOp::SnapshotMaterialize {
            snapshot_id,
            purpose: ah_executor_control_proto::MaterializePurpose::Seek,
        },
    )
    .await
    .expect_err("a seek through a planted link is refused in the helper");
    assert_eq!(refused.code, "path_refused", "{refused:?}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(
        !bytes_copied_below(&base, b"e1-svid-private-key", &daemon.join("identity.key")),
        "the key was copied"
    );
}

// ---------------------------------------------------------------------------
// Batch E2: task state on more than one executor, branch conversations, the
// single-task loop-state projections, the generic snapshot routes, and a
// branch's fork rolled back when its placement fails
// ---------------------------------------------------------------------------

/// Write `content` at `path`, creating its directories.
fn put_file(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directories");
    std::fs::write(path, content).expect("write the file");
}

/// `path`'s content, `None` when it does not exist.
fn file_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Every file below `dir` whose name has `.sync-conflict-` in it.
fn conflict_copies(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if entry.file_name().to_string_lossy().contains(".sync-conflict-") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

impl Cell {
    /// Wait until `check` holds, or fail with `what`.
    async fn wait_until<F>(&self, what: &str, mut check: F)
    where
        F: FnMut() -> bool,
    {
        let waited = timeout(STEP_TIMEOUT, async {
            while !check() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "{what} did not happen in time");
        self.record(format!("observed: {what}"));
    }

    /// `session_id`'s placement status (`hosted_executor_assignments.status`).
    async fn assignment_status(&self, session_id: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT status FROM public.hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(session_id)
        .fetch_optional(&self.admin)
        .await
        .expect("read a placement status")
    }

    /// Wait until `session_id`'s placement status is `status`.
    async fn wait_assignment(&self, session_id: &str, status: &str) {
        timeout(STEP_TIMEOUT, async {
            loop {
                if self.assignment_status(session_id).await.as_deref() == Some(status) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{session_id}'s placement never became {status}"));
    }

    /// The events the server recorded for `session_id` (its log lines
    /// included), as `GET /api/v1/sessions/{id}/events` replays them to
    /// `tenant`: what arrives within a few seconds, or until the stream of a
    /// finished session ends.
    async fn session_log(&self, tenant: &Tenant, session_id: &str) -> String {
        let mut response = self
            .client
            .get(format!(
                "{}/api/v1/sessions/{session_id}/events",
                self.base()
            ))
            .header("host", "agent-harbor.com")
            .header(reqwest::header::AUTHORIZATION, &tenant.bearer)
            .header("X-AH-Tenant", &tenant.org_id)
            .header("X-AH-Team", &tenant.team_id)
            .send()
            .await
            .expect("open the session's event stream");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the session's event stream"
        );
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while let Ok(Ok(Some(chunk))) = tokio::time::timeout_at(deadline, response.chunk()).await {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        self.record(format!("events of {session_id}: {text}"));
        text
    }

    /// Spawn a sub-session of `task` that only organization A's second
    /// executor can run, as a Manager does (`POST .../sub-sessions` with the
    /// task's SDK token); answers its id once it was placed there.
    async fn spawn_on_second_executor(&self, task: &str, prompt: &str) -> String {
        let sdk = self.sdk_token(&self.a, task);
        let spawned = self
            .post(
                &format!("/api/v1/tasks/{task}/sub-sessions"),
                Auth::Sdk(&sdk),
                json!({
                    "role": "implementation",
                    "prompt": prompt,
                    "agent": {
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "e2-model",
                        "count": 1,
                        "settings": {}
                    },
                    "requires": [{"feature": SECOND_EXECUTOR_FEATURE}],
                }),
            )
            .await;
        assert_eq!(
            spawned.status,
            StatusCode::CREATED,
            "spawn: {}",
            spawned.text
        );
        let session = spawned.body["id"].as_str().expect("the sub-session's id").to_string();
        assert_eq!(
            self.placement(&session).await.as_deref(),
            Some(self.a2().executor_id.as_str()),
            "a sub-session requiring what only the second executor has is placed there"
        );
        session
    }
}

/// Batch E2 (`specs/Hosted-Tenant-Isolation.md` §"Task state on more than one
/// executor"): a sub-session placed on another executor of the organization
/// than its task's gets the task's `.ah/` state copied into its workspace
/// before its agent starts, and what it changed merged back when it ends:
/// separate edits to a memory file merge, a file only it changed (a
/// structured one included) and a removal carry over, two different changes
/// are a conflict that keeps the task's version in place and the session's
/// beside it, logged on the session; nothing outside the task state is
/// touched on either side, and organization B's executor is reached by none
/// of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sub_session_on_another_executor_works_on_the_tasks_state_and_merges_it_back() {
    let cell = Cell::with_second_executor("sync").await;
    let (a, a2, b) = (&cell.a, cell.a2(), &cell.b);
    let workspace = shared_workspace_path("sync");
    let task_side = a.on_disk(&workspace);
    let replica = a2.on_disk(&workspace);
    std::fs::create_dir_all(b.on_disk(&workspace)).unwrap();
    let decisions = ".ah/memory/decisions.md";
    let procedures = ".ah/memory/procedures.md";
    let loop_state = ".ah/loop-state/loop-state.json";
    let graph = ".ah/graph/graph.json";
    let context = ".ah/context.md";
    put_file(
        &task_side.join(decisions),
        "# Decisions\n\n- d1 e2-secret\n- d2\n- d3\n- d4\n- d5\n",
    );
    put_file(&task_side.join(procedures), "# Procedures\n\n- p1\n- p2\n");
    put_file(
        &task_side.join(loop_state),
        r#"{"phase":"planning","iteration":1}"#,
    );
    put_file(&task_side.join(graph), r#"{"nodes":["plan"]}"#);
    put_file(&task_side.join(context), "context e2-secret v1\n");
    // Not task state: never carried in either direction.
    put_file(
        &task_side.join(".ah/backstore/blob.bin"),
        "e2-secret backstore",
    );
    put_file(
        &task_side.join(".ah/vm-recipe.toml"),
        "task checkout recipe\n",
    );
    // What the second executor's directory held before the task reached it.
    put_file(
        &replica.join(".ah/memory/stale.md"),
        "pre-existing on the replica\n",
    );
    put_file(
        &replica.join(decisions),
        "# Decisions\n\n- an older checkout\n",
    );
    put_file(
        &replica.join(".ah/vm-recipe.toml"),
        "replica checkout recipe\n",
    );
    // A replica file over the transfer limit is neither compared nor replaced.
    put_file(&task_side.join(".ah/memory/huge.md"), "small on the task\n");
    let huge = "x".repeat(4 * 1024 * 1024 + 1);
    put_file(&replica.join(".ah/memory/huge.md"), &huge);

    let (task, _root) = cell.create_task(a, &workspace, json!({})).await;
    let session = cell.spawn_on_second_executor(&task, "e2 remote work").await;
    let run = cell.wait_run(a2, &session).await;
    assert_eq!(
        run.cwd.as_deref().map(PathBuf::from),
        Some(replica.clone()),
        "the sub-session works in the task's workspace path on its own executor"
    );
    assert_eq!(
        run.prompt.as_deref(),
        Some("e2 remote work"),
        "the copy-in leaves the agent's prompt as it is"
    );
    // Copied in before the agent started.
    for path in [decisions, procedures, loop_state, graph, context] {
        assert_eq!(
            file_text(&replica.join(path)),
            file_text(&task_side.join(path)),
            "{path} was copied in before the agent started"
        );
    }
    assert!(
        !replica.join(".ah/memory/stale.md").exists(),
        "the first copy makes the replica's task state the task's"
    );
    assert!(
        !replica.join(".ah/backstore").exists(),
        "the backstore is not task state"
    );
    assert_eq!(
        file_text(&replica.join(".ah/vm-recipe.toml")).as_deref(),
        Some("replica checkout recipe\n"),
        "a checkout's recipe is not task state"
    );
    let copied = cell.session_log(a, &session).await;
    assert!(copied.contains("copied in"), "{copied}");
    assert!(
        copied.contains("stale.md"),
        "the copy names what it displaced: {copied}"
    );
    assert_eq!(
        file_text(&replica.join(".ah/memory/huge.md")).map(|text| text.len()),
        Some(huge.len()),
        "a file over the transfer limit is kept"
    );
    assert!(
        copied.contains("task state conflict at .ah/memory/huge.md")
            && copied.contains("transfer limit"),
        "a file over the transfer limit is reported: {copied}"
    );

    // The task and the session work concurrently.
    put_file(
        &task_side.join(decisions),
        "# Decisions\n\n- d1 e2-secret (the task)\n- d2\n- d3\n- d4\n- d5\n",
    );
    put_file(
        &task_side.join(procedures),
        "# Procedures\n\n- p1 by the task\n- p2\n",
    );
    put_file(&task_side.join(graph), r#"{"nodes":["plan","task-node"]}"#);
    put_file(
        &replica.join(decisions),
        "# Decisions\n\n- d1 e2-secret\n- d2\n- d3\n- d4\n- d5 (the session)\n",
    );
    put_file(
        &replica.join(procedures),
        "# Procedures\n\n- p1 by the session\n- p2\n",
    );
    put_file(&replica.join(graph), r#"{"nodes":["plan","session-node"]}"#);
    put_file(
        &replica.join(loop_state),
        r#"{"phase":"executing","iteration":2}"#,
    );
    put_file(
        &replica.join(".ah/memory/episodes/e2.md"),
        "an e2-secret episode\n",
    );
    std::fs::remove_file(replica.join(context)).unwrap();
    put_file(
        &replica.join(".ah/backstore/replica.bin"),
        "replica-only backstore",
    );

    cell.finish_run(a2, &session, 0).await;
    cell.wait_assignment(&session, "succeeded").await;

    let merged = "# Decisions\n\n- d1 e2-secret (the task)\n- d2\n- d3\n- d4\n- d5 (the session)\n";
    assert_eq!(
        file_text(&task_side.join(decisions)).as_deref(),
        Some(merged)
    );
    assert_eq!(file_text(&replica.join(decisions)).as_deref(), Some(merged));
    assert_eq!(
        file_text(&task_side.join(".ah/memory/episodes/e2.md")).as_deref(),
        Some("an e2-secret episode\n"),
        "a file only the session added is the task's"
    );
    assert_eq!(
        file_text(&task_side.join(loop_state)).as_deref(),
        Some(r#"{"phase":"executing","iteration":2}"#),
        "a structured file only the session changed is the task's"
    );
    assert!(
        !task_side.join(context).exists(),
        "the session's removal carried over"
    );
    // Two changes to one memory line, and to a structured file: conflicts.
    assert_eq!(
        file_text(&task_side.join(procedures)).as_deref(),
        Some("# Procedures\n\n- p1 by the task\n- p2\n"),
        "the task's version stays in place"
    );
    assert_eq!(
        file_text(&replica.join(procedures)),
        file_text(&task_side.join(procedures)),
        "the replica is brought back to the task's version"
    );
    assert_eq!(
        file_text(&task_side.join(graph)).as_deref(),
        Some(r#"{"nodes":["plan","task-node"]}"#),
        "a structured file is never merged textually"
    );
    let copies = conflict_copies(&task_side.join(".ah"));
    let kept: Vec<Option<String>> = copies.iter().map(|copy| file_text(copy)).collect();
    assert_eq!(copies.len(), 2, "one copy per conflict: {copies:?}");
    assert!(
        kept.contains(&Some(
            "# Procedures\n\n- p1 by the session\n- p2\n".to_string()
        )),
        "the session's memory version is kept beside the task's: {kept:?}"
    );
    assert!(
        kept.contains(&Some(r#"{"nodes":["plan","session-node"]}"#.to_string())),
        "the session's graph is kept beside the task's: {kept:?}"
    );
    let log = cell.session_log(a, &session).await;
    for expected in [
        "task state conflict at .ah/memory/procedures.md",
        "task state conflict at .ah/graph/graph.json",
        "merged back",
    ] {
        assert!(
            log.contains(expected),
            "the session's log says {expected:?}: {log}"
        );
    }
    // Never carried: the backstore and the checkouts' recipes.
    assert!(!task_side.join(".ah/backstore/replica.bin").exists());
    assert_eq!(
        file_text(&task_side.join(".ah/vm-recipe.toml")).as_deref(),
        Some("task checkout recipe\n")
    );
    assert_eq!(
        file_text(&replica.join(".ah/vm-recipe.toml")).as_deref(),
        Some("replica checkout recipe\n")
    );
    // The base lives on the task's executor, never on the replica's.
    assert!(task_side.join(".ah/sync/replicas").is_dir());
    assert!(!replica.join(".ah/sync").exists());
    // Organization B's executor took part in none of it.
    assert!(!b.on_disk(&workspace).join(".ah").exists());
    assert!(!cell.ran(b, &session).await);
    // The memory route now serves the merged file from the task's executor.
    let sdk = cell.sdk_token(a, &task);
    let read = cell
        .get(
            &format!("/api/v1/tasks/{task}/memory/decisions.md"),
            Auth::Sdk(&sdk),
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    assert!(read.text.contains("d5 (the session)"), "{}", read.text);
    cell.assert_server_disk_untouched(&[&workspace], "e2-secret");
    cell.finish().await;
}

/// Batch E2 review: two sub-sessions of one task on the second executor (one
/// replica: the same executor and directory) end at the same time, while the
/// task changed its own copy. Both merge-backs land, each exactly once: the
/// session's edits and the task's are both in the task's file, nothing is
/// reported as a conflict, no conflict copy is written, and both placements
/// finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_merge_backs_of_one_replica_land_once_each() {
    let cell = Cell::with_second_executor("sync-concurrent").await;
    let (a, a2) = (&cell.a, cell.a2());
    let workspace = shared_workspace_path("concurrent");
    let task_side = a.on_disk(&workspace);
    let replica = a2.on_disk(&workspace);
    let notes = ".ah/memory/notes.md";
    put_file(
        &task_side.join(notes),
        "# Notes\n\n- n1\n- n2\n- n3\n- n4\n- n5\n- n6\n",
    );
    // The task's workspace path exists on the second executor too.
    std::fs::create_dir_all(&replica).expect("the replica's directory");
    let (task, _root) = cell.create_task(a, &workspace, json!({})).await;
    let first = cell.spawn_on_second_executor(&task, "e2 concurrent one").await;
    let second = cell.spawn_on_second_executor(&task, "e2 concurrent two").await;
    cell.wait_run(a2, &first).await;
    cell.wait_run(a2, &second).await;
    assert_eq!(
        file_text(&replica.join(notes)),
        file_text(&task_side.join(notes)),
        "both sessions start on the task's state"
    );

    // The sessions (sharing their workspace) and the task edit far apart.
    put_file(
        &replica.join(notes),
        "# Notes\n\n- n1\n- n2\n- n3\n- n4\n- n5\n- n6 (the sessions)\n",
    );
    put_file(
        &replica.join(".ah/memory/episodes/concurrent.md"),
        "an episode\n",
    );
    put_file(
        &task_side.join(notes),
        "# Notes\n\n- n1 (the task)\n- n2\n- n3\n- n4\n- n5\n- n6\n",
    );
    tokio::join!(
        cell.finish_run(a2, &first, 0),
        cell.finish_run(a2, &second, 0)
    );
    cell.wait_assignment(&first, "succeeded").await;
    cell.wait_assignment(&second, "succeeded").await;

    let merged = "# Notes\n\n- n1 (the task)\n- n2\n- n3\n- n4\n- n5\n- n6 (the sessions)\n";
    assert_eq!(file_text(&task_side.join(notes)).as_deref(), Some(merged));
    assert_eq!(file_text(&replica.join(notes)).as_deref(), Some(merged));
    assert_eq!(
        file_text(&task_side.join(".ah/memory/episodes/concurrent.md")).as_deref(),
        Some("an episode\n")
    );
    let copies = conflict_copies(&task_side.join(".ah"));
    assert!(copies.is_empty(), "no conflict copy: {copies:?}");
    for session in [&first, &second] {
        let log = cell.session_log(a, session).await;
        assert!(log.contains("merged back"), "{session}: {log}");
        assert!(
            !log.contains("task state conflict"),
            "{session} reports no conflict: {log}"
        );
    }
    cell.finish().await;
}

/// Batch E2: a sub-session that ends while its task's executor is
/// disconnected keeps its merge pending (its placement stays `merging`,
/// durably), and the merge lands once a new instance of the server has
/// recovered it at boot and the executor is back: a merge is never dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_merge_that_cannot_reach_the_tasks_executor_waits_and_survives_a_restart() {
    let mut cell = Cell::with_second_executor("sync-durable").await;
    let workspace = shared_workspace_path("durable");
    let task_side = cell.a.on_disk(&workspace);
    let replica = cell.a2().on_disk(&workspace);
    put_file(
        &task_side.join(".ah/memory/decisions.md"),
        "# Decisions\n\n- d1\n",
    );
    std::fs::create_dir_all(&replica).unwrap();
    let (task, _root) = cell.create_task(&cell.a, &workspace, json!({})).await;
    let session = cell.spawn_on_second_executor(&task, "e2 offline work").await;
    cell.wait_run(cell.a2(), &session).await;
    assert!(
        replica.join(".ah/memory/decisions.md").exists(),
        "copied in"
    );
    put_file(
        &replica.join(".ah/memory/episodes/offline.md"),
        "written while the task's executor was away\n",
    );

    cell.disconnect(&cell.a).await;
    cell.finish_run(cell.a2(), &session, 0).await;
    cell.wait_assignment(&session, "merging").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        cell.assignment_status(&session).await.as_deref(),
        Some("merging"),
        "the merge waits for the task's executor"
    );
    assert!(!task_side.join(".ah/memory/episodes/offline.md").exists());
    let pending = cell.session_log(&cell.a, &session).await;
    assert!(pending.contains("pending"), "{pending}");

    cell.restart_server().await;
    cell.connect(&cell.a).await;
    let landed = task_side.join(".ah/memory/episodes/offline.md");
    cell.wait_until("the merge lands after the restart", || landed.exists()).await;
    cell.wait_assignment(&session, "succeeded").await;
    assert_eq!(
        file_text(&task_side.join(".ah/memory/episodes/offline.md")).as_deref(),
        Some("written while the task's executor was away\n"),
        "the merge landed after the restart"
    );
    cell.finish().await;
}

/// Write a session recording, as an executor's recorder keeps it, holding
/// `turns` as the user's messages with a reply after each.
fn write_recording(path: &Path, session_id: &str, turns: &[&str]) {
    use ah_recorder::format::RecAgentEvent;
    use ah_recorder::{AhrWriter, Record, WriterConfig};
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = AhrWriter::create(path, WriterConfig::default()).expect("create a recording");
    let mut events = vec![ah_core::ObservedEventKind::SessionInfo {
        session_id: session_id.to_string(),
        cwd: String::new(),
        metadata: json!({}),
    }];
    for turn in turns {
        events.push(ah_core::ObservedEventKind::UserMessage {
            content: (*turn).to_string(),
        });
        events.push(ah_core::ObservedEventKind::AgentMessage {
            content: format!("a reply to {turn}"),
            is_thinking: false,
        });
    }
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                1_000_000 * (index as u64 + 1),
                index as u32,
                0,
                serde_json::to_vec(event).unwrap(),
            )))
            .expect("append a recorded event");
    }
    drop(writer);
}

/// Batch E2 (`specs/Hosted-Tenant-Isolation.md` §"Branches"): a hosted branch's
/// child carries its parent's conversation, read from the parent's executor's
/// own recording of the parent's run: it is launched with the parent's user
/// turns and then the injected message replayed as its prompt, and the branch
/// says it was reconstructed by replay. A parent its executor recorded nothing
/// for leaves the child unseeded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hosted_branch_carries_its_parents_conversation() {
    let cell = Cell::new("branch-conversation").await;
    let a = &cell.a;
    let workspace = shared_workspace_path("conversation");
    let a_workspace = a.on_disk(&workspace);
    put_file(&a_workspace.join("state.txt"), "at the snapshot\n");
    let (_task, parent) = cell.create_task(a, &workspace, json!({})).await;
    write_recording(
        &a.disk
            .path()
            .join(DAEMON_STATE_DIR)
            .join("recordings")
            .join(&parent)
            .join("events.ahr"),
        &parent,
        &["e2 first user turn", "e2 second user turn"],
    );
    let snapshot = cell
        .post(
            &format!("/api/v1/sessions/{parent}/fs-snapshots"),
            Auth::Member(a),
            json!({"label": "e2 snapshot"}),
        )
        .await;
    assert_eq!(snapshot.status, StatusCode::CREATED, "{}", snapshot.text);
    let snapshot_id = snapshot.body["id"].as_str().unwrap().to_string();

    let branch = cell
        .post(
            &format!("/api/v1/sessions/{parent}/branch"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id, "injectedMessage": "e2 injected message"}),
        )
        .await;
    assert_eq!(branch.status, StatusCode::CREATED, "{}", branch.text);
    assert_eq!(
        branch.body["contextReconstruction"], "replay",
        "{}",
        branch.text
    );
    assert!(
        branch.body["contextReconstructionWarning"]
            .as_str()
            .is_some_and(|warning| warning.contains("prompt replay")),
        "{}",
        branch.text
    );
    let child = branch.body["id"].as_str().unwrap().to_string();
    let run = cell.wait_run(a, &child).await;
    assert_eq!(
        run.prompt.as_deref(),
        Some("e2 first user turn\n\ne2 second user turn\n\ne2 injected message"),
        "the child replays its parent's turns, then its own message"
    );

    // A parent with no recording on its executor: the child starts fresh.
    let (_task, bare) = cell.create_task(a, &workspace, json!({})).await;
    let snapshot = cell
        .post(
            &format!("/api/v1/sessions/{bare}/fs-snapshots"),
            Auth::Member(a),
            json!({"label": "bare"}),
        )
        .await;
    assert_eq!(snapshot.status, StatusCode::CREATED, "{}", snapshot.text);
    let branch = cell
        .post(
            &format!("/api/v1/sessions/{bare}/branch"),
            Auth::Member(a),
            json!({
                "snapshotId": snapshot.body["id"].as_str().unwrap(),
                "injectedMessage": "only this"
            }),
        )
        .await;
    assert_eq!(branch.status, StatusCode::CREATED, "{}", branch.text);
    assert!(
        branch.body["contextReconstruction"].is_null(),
        "{}",
        branch.text
    );
    let run = cell.wait_run(a, branch.body["id"].as_str().unwrap()).await;
    assert_eq!(run.prompt.as_deref(), Some("only this"));
    cell.assert_server_disk_untouched(&[&workspace], "e2 first user turn");
    cell.finish().await;
}

/// Batch E2 (`specs/Hosted-Tenant-Isolation.md` §"Branches"): a branch whose
/// child cannot be placed after its parent's executor forked the snapshot
/// leaves no fork behind on the executor; a later branch still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hosted_branch_whose_placement_fails_leaves_no_fork_behind() {
    let cell = Cell::new("branch-rollback").await;
    let a = &cell.a;
    let workspace = shared_workspace_path("rollback");
    let a_workspace = a.on_disk(&workspace);
    put_file(
        &a_workspace.join("state.txt"),
        "e2-secret at the snapshot\n",
    );
    let (_task, parent) = cell.create_task(a, &workspace, json!({})).await;
    let snapshot = cell
        .post(
            &format!("/api/v1/sessions/{parent}/fs-snapshots"),
            Auth::Member(a),
            json!({"label": "e2 snapshot"}),
        )
        .await;
    assert_eq!(snapshot.status, StatusCode::CREATED, "{}", snapshot.text);
    let snapshot_id = snapshot.body["id"].as_str().unwrap().to_string();
    let forks = a_workspace.parent().unwrap().join(".ah-session-branches");

    // The database refuses the child's placement after the fork.
    sqlx::raw_sql(
        "CREATE FUNCTION public.e2_refuse_placement() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'e2: the placement is refused'; END $$; \
         CREATE TRIGGER e2_refuse_placement BEFORE INSERT ON public.hosted_executor_assignments \
         FOR EACH ROW EXECUTE FUNCTION public.e2_refuse_placement();",
    )
    .execute(&cell.admin)
    .await
    .expect("install the refusing trigger");
    let refused = cell
        .post(
            &format!("/api/v1/sessions/{parent}/branch"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id, "name": "e2-refused"}),
        )
        .await;
    assert!(
        refused.status.is_server_error(),
        "the branch fails: {} {}",
        refused.status,
        refused.text
    );
    cell.wait_until("the refused branch's fork is discarded", || {
        std::fs::read_dir(&forks).map(|entries| entries.count()).unwrap_or(0) == 0
    })
    .await;

    sqlx::raw_sql(
        "DROP TRIGGER e2_refuse_placement ON public.hosted_executor_assignments; \
         DROP FUNCTION public.e2_refuse_placement();",
    )
    .execute(&cell.admin)
    .await
    .expect("remove the refusing trigger");
    let branch = cell
        .post(
            &format!("/api/v1/sessions/{parent}/branch"),
            Auth::Member(a),
            json!({"snapshotId": snapshot_id, "name": "e2-placed"}),
        )
        .await;
    assert_eq!(branch.status, StatusCode::CREATED, "{}", branch.text);
    let child = branch.body["id"].as_str().unwrap().to_string();
    assert!(
        forks.join(&child).is_dir(),
        "a placed branch keeps its fork"
    );
    assert_eq!(
        std::fs::read_dir(&forks).unwrap().count(),
        1,
        "only the placed branch's fork exists"
    );
    cell.finish().await;
}

/// Batch E2: `GET /api/v1/tasks/{id}` and its `sessions` and `features` routes
/// read a hosted task's loop state from the task's executor; the listing does
/// not; another organization naming the same path reads its own; with the
/// executor disconnected the projections are absent and the routes still
/// answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_single_task_routes_read_the_loop_state_from_the_tasks_executor() {
    let cell = Cell::new("projections").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("projections");
    std::fs::create_dir_all(a.on_disk(&workspace)).unwrap();
    std::fs::create_dir_all(b.on_disk(&workspace)).unwrap();
    let (task_a, root_a) = cell.create_task(a, &workspace, json!({})).await;
    let (task_b, _) = cell.create_task(b, &workspace, json!({})).await;
    let loop_state = |phase: &str, summary: &str, iteration: u32, session: &str| {
        json!({
            "phase": phase,
            "executiveSummary": summary,
            "iteration": iteration,
            "strategy": "milestone",
            "sessionIds": [session],
        })
        .to_string()
    };
    put_file(
        &a.on_disk(&workspace).join(".ah/loop-state/loop-state.json"),
        &loop_state("implementing", "e2-secret summary of A", 7, &root_a),
    );
    put_file(
        &a.on_disk(&workspace).join(".ah/loop-state/task-config.json"),
        &json!({"parentSessionId": root_a}).to_string(),
    );
    put_file(
        &a.on_disk(&workspace).join(".ah/loop-state/feature-catalog.json"),
        &json!([{
            "id": "f1", "name": "e2 feature", "description": "d", "status": "in_progress",
            "priority": "high", "complexity": "small"
        }])
        .to_string(),
    );
    put_file(
        &b.on_disk(&workspace).join(".ah/loop-state/loop-state.json"),
        &loop_state("reviewing", "B's own summary", 2, "none"),
    );

    let task = cell.get(&format!("/api/v1/tasks/{task_a}"), Auth::Member(a)).await;
    assert_eq!(task.status, StatusCode::OK, "{}", task.text);
    assert_eq!(task.body["phase"], "implementing", "{}", task.text);
    assert_eq!(
        task.body["executive_summary"], "e2-secret summary of A",
        "{}",
        task.text
    );
    assert_eq!(task.body["iteration"], 7, "{}", task.text);
    let sessions = cell.get(&format!("/api/v1/tasks/{task_a}/sessions"), Auth::Member(a)).await;
    assert_eq!(sessions.status, StatusCode::OK, "{}", sessions.text);
    let root = sessions.body["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|session| session["id"] == root_a.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("the root session is listed: {}", sessions.text));
    assert_eq!(
        root["role"], "startup",
        "the loop driver's session: {}",
        sessions.text
    );
    let features = cell.get(&format!("/api/v1/tasks/{task_a}/features"), Auth::Member(a)).await;
    assert_eq!(features.status, StatusCode::OK, "{}", features.text);
    assert_eq!(features.body["total"], 1, "{}", features.text);
    assert_eq!(
        features.body["by_status"]["in_progress"], 1,
        "{}",
        features.text
    );

    // The listing never asks an executor.
    let listing = cell.get("/api/v1/tasks", Auth::Member(a)).await;
    assert_eq!(listing.status, StatusCode::OK, "{}", listing.text);
    assert!(
        !listing.text.contains("e2-secret summary"),
        "{}",
        listing.text
    );
    // Organization B, naming the same path, reads its own executor.
    let task = cell.get(&format!("/api/v1/tasks/{task_b}"), Auth::Member(b)).await;
    assert_eq!(task.body["phase"], "reviewing", "{}", task.text);
    assert!(!task.text.contains("e2-secret"), "{}", task.text);

    cell.disconnect(a).await;
    let task = cell.get(&format!("/api/v1/tasks/{task_a}"), Auth::Member(a)).await;
    assert_eq!(
        task.status,
        StatusCode::OK,
        "offline is not a failure: {}",
        task.text
    );
    assert!(task.body["phase"].is_null(), "{}", task.text);
    let features = cell.get(&format!("/api/v1/tasks/{task_a}/features"), Auth::Member(a)).await;
    assert_eq!(features.status, StatusCode::OK, "{}", features.text);
    assert_eq!(features.body["total"], 0, "{}", features.text);
    cell.assert_server_disk_untouched(&[&workspace], "e2-secret");
    cell.finish().await;
}

/// Batch E2: the generic snapshot routes serve a hosted session's
/// executor-held snapshots through their registry entries: the list and the
/// snapshot from the registry, the diff from the executor, and a deletion or a
/// reclaim on the executor and then in the registry (the newest snapshot is
/// pinned as the active one, as locally). Another organization sees none of
/// it; a blob read without its snapshot names the form that works; an
/// executor that is not connected is `503` and keeps the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_generic_snapshot_routes_serve_executor_held_snapshots() {
    let cell = Cell::new("generic-snapshots").await;
    let (a, b) = (&cell.a, &cell.b);
    let workspace = shared_workspace_path("generic");
    let a_workspace = a.on_disk(&workspace);
    put_file(&a_workspace.join("state.txt"), "e2-secret first\n");
    let (_task, session) = cell.create_task(a, &workspace, json!({})).await;
    let mut ids = Vec::new();
    for (label, content) in [
        ("one", "e2-secret first\n"),
        ("two", "e2-secret second\n"),
        ("three", "e2-secret third\n"),
    ] {
        put_file(&a_workspace.join("state.txt"), content);
        let snapshot = cell
            .post(
                &format!("/api/v1/sessions/{session}/fs-snapshots"),
                Auth::Member(a),
                json!({"label": label}),
            )
            .await;
        assert_eq!(snapshot.status, StatusCode::CREATED, "{}", snapshot.text);
        ids.push(snapshot.body["id"].as_str().unwrap().to_string());
    }
    let listed = |response: &Response| -> Vec<String> {
        response.body["snapshots"]
            .as_array()
            .map(|snapshots| {
                snapshots.iter().filter_map(|s| s["id"].as_str().map(str::to_string)).collect()
            })
            .unwrap_or_default()
    };
    let list = cell.get("/api/v1/snapshots", Auth::Member(a)).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert_eq!(listed(&list), ids, "{}", list.text);
    let list = cell
        .get(
            &format!("/api/v1/snapshots?sessionId={session}"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(listed(&list), ids, "{}", list.text);
    let one = cell.get(&format!("/api/v1/snapshots/{}", ids[0]), Auth::Member(a)).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text);
    assert_eq!(one.body["id"], ids[0].as_str(), "{}", one.text);
    let diff = cell
        .get(
            &format!("/api/v1/snapshots/{}/diff?against={}", ids[1], ids[0]),
            Auth::Member(a),
        )
        .await;
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.text);
    assert!(diff.text.contains("state.txt"), "{}", diff.text);

    // Another organization: nothing listed, a snapshot answered as missing.
    let b_list = cell.get("/api/v1/snapshots", Auth::Member(b)).await;
    assert!(listed(&b_list).is_empty(), "{}", b_list.text);
    let cross = cell.get(&format!("/api/v1/snapshots/{}", ids[0]), Auth::Member(b)).await;
    let missing = cell.get(&format!("/api/v1/snapshots/{}x", ids[0]), Auth::Member(b)).await;
    assert_eq!(
        cross.status, missing.status,
        "{} | {}",
        cross.text, missing.text
    );
    assert_eq!(
        cross.text.replace(&ids[0], "<id>"),
        missing.text.replace(&format!("{}x", ids[0]), "<id>")
    );
    let cross_delete = cell
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/snapshots/{}", ids[1]),
            Auth::Member(b),
            None,
            &[],
        )
        .await;
    assert_ne!(cross_delete.status, StatusCode::OK, "{}", cross_delete.text);
    let cross_reclaim = cell
        .post(
            &format!("/api/v1/sessions/{session}/fs-snapshots/reclaim"),
            Auth::Member(b),
            json!({"snapshotIds": [ids[0]]}),
        )
        .await;
    assert_eq!(
        cross_reclaim.status,
        StatusCode::NOT_FOUND,
        "{}",
        cross_reclaim.text
    );

    // A blob of an executor-held snapshot is read with its snapshot.
    let manifest = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{}/manifest", ids[0]),
            Auth::Member(a),
        )
        .await;
    let hash = manifest.body["entries"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["path"] == "state.txt"))
        .and_then(|entry| entry["hash"].as_str())
        .unwrap_or_else(|| panic!("state.txt in the manifest: {}", manifest.text))
        .to_string();
    let bare_blob = cell
        .get(
            &format!("/api/v1/agentharborfs/blobs/b3/{hash}"),
            Auth::Member(a),
        )
        .await;
    assert_eq!(
        bare_blob.status,
        StatusCode::NOT_FOUND,
        "{}",
        bare_blob.text
    );
    assert!(bare_blob.text.contains("?snapshot="), "{}", bare_blob.text);

    // Delete the middle snapshot, reclaim the first; the newest is pinned.
    let deleted = cell
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/snapshots/{}", ids[1]),
            Auth::Member(a),
            None,
            &[],
        )
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text);
    let gone = cell
        .get(
            &format!("/api/v1/agentharborfs/snapshots/{}/manifest", ids[1]),
            Auth::Member(a),
        )
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.text);
    let reclaimed = cell
        .post(
            &format!("/api/v1/sessions/{session}/fs-snapshots/reclaim"),
            Auth::Member(a),
            json!({"snapshotIds": [ids[0], ids[2]]}),
        )
        .await;
    assert_eq!(reclaimed.status, StatusCode::OK, "{}", reclaimed.text);
    assert_eq!(
        reclaimed.body["deleted"],
        json!([ids[0]]),
        "{}",
        reclaimed.text
    );
    assert_eq!(
        reclaimed.body["rejected"][0]["id"],
        ids[2].as_str(),
        "the active snapshot is pinned: {}",
        reclaimed.text
    );
    let registry: Vec<String> =
        sqlx::query_scalar("SELECT ref FROM public.fs_snapshots WHERE session_id = $1 ORDER BY id")
            .bind(&session)
            .fetch_all(&cell.admin)
            .await
            .unwrap();
    assert_eq!(
        registry,
        vec![ids[2].clone()],
        "only the kept snapshot's entry remains"
    );
    let list = cell.get("/api/v1/snapshots", Auth::Member(a)).await;
    assert_eq!(listed(&list), vec![ids[2].clone()], "{}", list.text);

    cell.disconnect(a).await;
    let offline = cell
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/snapshots/{}", ids[2]),
            Auth::Member(a),
            None,
            &[],
        )
        .await;
    assert_executor_unavailable(&offline, "delete");
    let registry: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.fs_snapshots WHERE session_id = $1")
            .bind(&session)
            .fetch_one(&cell.admin)
            .await
            .unwrap();
    assert_eq!(
        registry, 1,
        "an unreachable executor's snapshot keeps its entry"
    );
    cell.assert_server_disk_untouched(&[&workspace], "e2-secret");
    cell.finish().await;
}

/// The first line of an ah-lib prompt asset: a heading no agent's own system
/// prompt carries, so its presence is attributable to assembly.
fn ah_lib_heading(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib").join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .lines()
        .next()
        .expect("a heading")
        .trim()
        .to_string()
}

/// Enabled-Practices EP2, hosted placements (`specs/Enabled-Practices.md`
/// § "Prompt assembly"; `specs/Hosted-Tenant-Isolation.md` § "Assembled
/// prompts"): an SDK spawn placed on an organization's executor carries the
/// prompt the server assembled for its role, in `ExecuteAgent`'s
/// `prompt_snapshot`, recorded under forced row-level security in
/// `session_prompt_snapshots`.
///
/// * A sub-session whose work only an executor built before the field could
///   take (it advertises the work's requirement but not
///   `sessions.prompt_snapshot`) is refused before anything is placed, the
///   refusal naming the capability.
/// * A sub-session of role `implementation` is placed on the executor that
///   advertises it, and the command it receives carries a snapshot that
///   verifies, whose system text is the base prompt followed by the role's
///   prompt; the organization's `session_prompt_snapshots` row holds exactly
///   what was sent. The task's own session names no role and is handed no
///   snapshot (its launcher assembles the no-role base prompt itself).
/// * A sub-session of that one, of role `reviewer`, inherits its parent's
///   configuration snapshot (read back in the organization's signed
///   transaction) and assembles its own role's prompt. The organization's
///   configuration changes between the two spawns — a practice the parent
///   ran with (`figma-wireframing`, enabled at the organization scope) is
///   disabled — and the child still carries the parent's configuration and
///   Extension versions, the disabled practice included; a parentless spawn
///   made after the change (the control) is assembled afresh and has neither.
///
/// The executor is the production pull-RPC dispatcher with a recording
/// `execute_agent` ([`MachineServices`], justified in the module
/// documentation): what is under test is what the server places and sends;
/// the executor's delivery of the snapshot to a real agent is the
/// executor-placement leg of `e2e_practices_prompt_reaches_agent_per_launch_path`
/// (`tests/e2e-tests/loop-modes/tests/enabled_practices_ep2.rs`).
///
/// Postgres-gated: it needs the ephemeral PostgreSQL `DATABASE_URL` names
/// (`scripts/with-ephemeral-postgres.sh`), like every test of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_sdk_spawn_carries_the_assembled_prompt_to_its_executor() {
    // Organization A's second executor advertises the second-executor feature
    // but not `sessions.prompt_snapshot`: an executor built before the field.
    let cell =
        Cell::with_second_executor_advertising("prompt-snapshot", vec![SECOND_EXECUTOR_FEATURE])
            .await;
    let a = &cell.a;
    // A practice the organization enables before the task starts: every
    // fresh assembly from now on records it in its task Extension set.
    let enabled = cell
        .put(
            "/api/v1/extensions/defaults",
            Auth::Member(a),
            json!({"scope": "org", "add": [{"name": PRACTICE}]}),
        )
        .await;
    assert!(
        enabled.status.is_success(),
        "enable {PRACTICE} for organization A: {}",
        enabled.text
    );
    let workspace = shared_workspace_path("prompt");
    std::fs::create_dir_all(a.on_disk(&workspace)).expect("A's workspace on its executor");
    let (task, root) = cell.create_task(a, &workspace, json!({})).await;
    let root_run = cell.wait_run(a, &root).await;
    assert!(
        root_run.prompt_snapshot.is_none(),
        "a session that names no role gets no server-assembled prompt snapshot"
    );
    let sdk = cell.sdk_token(a, &task);
    let spawn = |role: &'static str, prompt: &'static str, extra: Value| {
        let mut body = json!({
            "role": role,
            "prompt": prompt,
            "agent": {
                "agent": {"software": "Codex", "version": "latest"},
                "model": "ep2-model",
                "count": 1,
                "settings": {}
            },
        });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                body.insert(key.clone(), value.clone());
            }
        }
        body
    };

    let refused = cell
        .post(
            &format!("/api/v1/tasks/{task}/sub-sessions"),
            Auth::Sdk(&sdk),
            spawn(
                "implementation",
                "EP2 hosted: only an old executor qualifies",
                json!({"requires": [{"feature": SECOND_EXECUTOR_FEATURE}]}),
            ),
        )
        .await;
    cell.record(format!(
        "spawn on an old executor: {} {}",
        refused.status, refused.text
    ));
    assert_eq!(
        refused.status,
        StatusCode::CONFLICT,
        "a session the server assembles a prompt for is not placed on an executor that cannot \
         deliver it: {}",
        refused.text
    );
    assert!(
        refused.text.contains(PROMPT_SNAPSHOT_FEATURE),
        "the refusal names the missing capability: {}",
        refused.text
    );
    assert!(
        cell.a2().runs.lock().await.is_empty(),
        "nothing ran on the old executor"
    );

    let spawned = cell
        .post(
            &format!("/api/v1/tasks/{task}/sub-sessions"),
            Auth::Sdk(&sdk),
            spawn("implementation", "EP2 hosted: implement", json!({})),
        )
        .await;
    assert_eq!(
        spawned.status,
        StatusCode::CREATED,
        "spawn: {}",
        spawned.text
    );
    let sub = spawned.body["id"].as_str().expect("the sub-session's id").to_string();
    assert_eq!(
        cell.placement(&sub).await.as_deref(),
        Some(a.executor_id.as_str()),
        "the sub-session is placed on the executor that delivers its prompt"
    );
    let run = cell.wait_run(a, &sub).await;
    let delivered = run
        .prompt_snapshot
        .clone()
        .unwrap_or_else(|| panic!("the command carried no assembled prompt; run={run:?}"));
    let snapshot = ah_prompt_assembly::PromptSnapshot::from_json(&delivered)
        .expect("the delivered snapshot verifies");
    assert_eq!(snapshot.role, "implementation");
    let base = ah_lib_heading("AH-lite-system-prompt.md");
    let role = ah_lib_heading("roles/implementation/lite-prompt.md");
    assert!(
        snapshot.system_text.starts_with(&base),
        "the system text starts with the base prompt"
    );
    assert!(
        snapshot.system_text.find(&role).is_some_and(|at| at > 0),
        "the role prompt follows the base prompt"
    );
    let recorded: (String, String) = sqlx::query_as(
        "SELECT org_id, snapshot FROM public.session_prompt_snapshots WHERE session_id = $1",
    )
    .bind(&sub)
    .fetch_one(&cell.admin)
    .await
    .expect("the snapshot is recorded");
    assert_eq!(
        recorded.0, a.org_id,
        "recorded under the session's organization"
    );
    assert_eq!(
        recorded.1, delivered,
        "the executor received exactly the recorded snapshot"
    );
    let names = |snapshot: &ah_prompt_assembly::PromptSnapshot| {
        snapshot
            .task_extensions
            .iter()
            .map(|version| version.name.clone())
            .collect::<Vec<_>>()
    };
    assert!(
        names(&snapshot).iter().any(|name| name == PRACTICE),
        "the parent ran with the organization's {PRACTICE}: {:?}",
        snapshot.task_extensions
    );

    // The organization's configuration changes after the parent started.
    let disabled = cell
        .put(
            "/api/v1/extensions/defaults",
            Auth::Member(a),
            json!({"scope": "org", "remove": [PRACTICE]}),
        )
        .await;
    assert!(
        disabled.status.is_success(),
        "disable {PRACTICE} for organization A: {}",
        disabled.text
    );
    // The control: a parentless spawn now is assembled afresh, from the
    // changed configuration, so what the child carries below is inherited,
    // not what a fresh assembly would give it.
    let fresh = cell
        .post(
            &format!("/api/v1/tasks/{task}/sub-sessions"),
            Auth::Sdk(&sdk),
            spawn("reviewer", "EP2 hosted: a fresh review", json!({})),
        )
        .await;
    assert_eq!(fresh.status, StatusCode::CREATED, "spawn: {}", fresh.text);
    let fresh = fresh.body["id"].as_str().expect("the fresh spawn's id").to_string();
    let fresh_snapshot = ah_prompt_assembly::PromptSnapshot::from_json(
        cell.wait_run(a, &fresh)
            .await
            .prompt_snapshot
            .as_deref()
            .expect("the fresh spawn's assembled prompt"),
    )
    .expect("the fresh spawn's snapshot verifies");
    assert!(
        !names(&fresh_snapshot).iter().any(|name| name == PRACTICE),
        "a fresh assembly no longer has the disabled {PRACTICE}: {:?}",
        fresh_snapshot.task_extensions
    );
    assert_ne!(
        fresh_snapshot.config, snapshot.config,
        "a fresh assembly reads the changed configuration"
    );

    let child = cell
        .post(
            &format!("/api/v1/tasks/{task}/sub-sessions"),
            Auth::Sdk(&sdk),
            spawn(
                "reviewer",
                "EP2 hosted: review",
                json!({"parentSessionIds": [sub]}),
            ),
        )
        .await;
    assert_eq!(child.status, StatusCode::CREATED, "spawn: {}", child.text);
    let child = child.body["id"].as_str().expect("the child's id").to_string();
    let child_run = cell.wait_run(a, &child).await;
    let child_snapshot = ah_prompt_assembly::PromptSnapshot::from_json(
        child_run.prompt_snapshot.as_deref().expect("the child's assembled prompt"),
    )
    .expect("the child's snapshot verifies");
    assert_eq!(child_snapshot.role, "reviewer");
    assert!(
        child_snapshot
            .system_text
            .contains(&ah_lib_heading("roles/reviewer/lite-prompt.md")),
        "the child assembled its own role's prompt"
    );
    assert_eq!(
        child_snapshot.config, snapshot.config,
        "the child inherited its parent's configuration snapshot, not the changed one"
    );
    assert_eq!(
        child_snapshot.task_extensions, snapshot.task_extensions,
        "the child carries its parent's Extension versions, the practice disabled since \
         included"
    );
    cell.finish().await;
}

/// The practice the organization enables, then disables, in
/// [`hosted_sdk_spawn_carries_the_assembled_prompt_to_its_executor`]: a
/// built-in Extension (`ah-lib/extensions/`), so every server resolves it.
const PRACTICE: &str = "figma-wireframing";

/// The marker a fixture practice's prompt program prints, which only a
/// session whose task request selected that practice for its role carries.
const SELECTED_MARKER: &str = "EP2-SELECTED-FOR-IMPLEMENTATION";

/// How long that program takes: long enough that a prompt assembled when the
/// session is dispatched, after the creating request returned, could not be
/// recorded yet when the request returns.
const PROGRAM_SECONDS: u64 = 2;

/// Install, in the Extension store under `ah_home`, a practice whose role
/// fragment is a prompt program that takes [`PROGRAM_SECONDS`] and prints
/// [`SELECTED_MARKER`]. Nothing enables it: only a task request's per-role
/// selection brings it into a session. It is recorded as signed by a known
/// publisher: no other may bring a prompt program or run on an executor.
fn install_selected_practice(ah_home: &Path) {
    let dir = ah_home.join("extensions/selected-guidance");
    std::fs::create_dir_all(dir.join("prompts")).expect("create the fixture practice");
    std::fs::write(
        dir.join("extension.toml"),
        "name = \"selected-guidance\"\nversion = \"1.0.0\"\n\
         description = \"EP2 fixture: a practice only a task request selects\"\n\
         categories = [\"practice\"]\n\n\
         [[prompt_fragments]]\nid = \"selected\"\ntarget = \"role\"\norder = 70\n\
         program = \"prompts/selected.sh\"\n",
    )
    .expect("write the fixture manifest");
    let program = dir.join("prompts/selected.sh");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\ncat >/dev/null\nsleep {PROGRAM_SECONDS}\n\
             printf '## Selected guidance ({SELECTED_MARKER})\\n'\n"
        ),
    )
    .expect("write the fixture program");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make the fixture program executable");
    }
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)
    .expect("the record of a signed install");
}

/// Enabled-Practices EP2, hosted placements (`specs/Enabled-Practices.md`
/// § "Prompt assembly": assembly happens once per session, at creation;
/// `specs/Hosted-Tenant-Isolation.md` § "Assembled prompts"): a task
/// session's prompt is assembled from the task request — its per-role
/// Extension selection (`extras.roles.implementation.with`) included — and
/// recorded in the transaction that places the session, so a dispatch the
/// server recovers after a restart, which has no request in hand, sends what
/// was assembled from it.
///
/// * When `POST /api/v1/tasks` answers, the session's
///   `session_prompt_snapshots` row already exists (its prompt program takes
///   [`PROGRAM_SECONDS`], so a prompt assembled at dispatch could not have
///   been recorded yet), its system text carries the fragment of the practice
///   only the request selected, and it records that selection.
/// * After a restart, the server recovers the placement (its agent is still
///   running) and dispatches it again; the session is not failed, the
///   executor's command carries exactly the recorded snapshot, and the run
///   then completes.
///
/// The executor is the production pull-RPC dispatcher with a recording
/// `execute_agent` ([`MachineServices`], justified in the module
/// documentation). The fixture practice is installed in an Extension store
/// of the test's own (`AH_HOME`), which the in-process server reads.
///
/// Postgres-gated: it needs the ephemeral PostgreSQL `DATABASE_URL` names
/// (`scripts/with-ephemeral-postgres.sh`), like every test of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_task_prompt_is_recorded_when_placed_and_survives_a_restart() {
    let ah_home = tempfile::tempdir().expect("the server's AH_HOME");
    install_selected_practice(ah_home.path());
    // SAFETY: set once, before the server (the only reader) starts; nextest
    // runs each test in its own process.
    unsafe { std::env::set_var("AH_HOME", ah_home.path()) };
    let mut cell = Cell::new("prompt-restart").await;
    let workspace = shared_workspace_path("prompt-restart");
    std::fs::create_dir_all(cell.a.on_disk(&workspace)).expect("A's workspace on its executor");
    let body = json!({
        "prompt": "EP2 hosted: implement",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "output": {"format": "text", "flavor": "native"},
        "agents": [{
            "agent": {"software": "Codex", "version": "latest"},
            "model": "ep2-model",
            "count": 1,
            "settings": {}
        }],
        "taskExecutor": {"engine": "native"},
        "labels": {"agentHarbor.executorId": cell.a.executor_id, "role": "implementation"},
        "extensions": {"roles": {"implementation": {"with": [{"name": "selected-guidance"}]}}}
    });
    let started = std::time::Instant::now();
    let created = cell.post("/api/v1/tasks", Auth::Member(&cell.a), body).await;
    assert_eq!(
        created.status,
        StatusCode::CREATED,
        "create the task: {}",
        created.text
    );
    cell.record(format!("POST /api/v1/tasks took {:?}", started.elapsed()));
    let session = created.body["session_ids"][0].as_str().expect("the session").to_string();

    let recorded: Option<String> = sqlx::query_scalar(
        "SELECT snapshot FROM public.session_prompt_snapshots WHERE session_id = $1",
    )
    .bind(&session)
    .fetch_optional(&cell.admin)
    .await
    .expect("read the session's snapshot");
    let recorded =
        recorded.expect("the session's prompt is recorded when the creating request answers");
    let snapshot = ah_prompt_assembly::PromptSnapshot::from_json(&recorded)
        .expect("the recorded snapshot verifies");
    assert_eq!(snapshot.role, "implementation");
    assert!(
        snapshot.system_text.contains(SELECTED_MARKER),
        "the request's per-role selection shaped the prompt: {}",
        snapshot.system_text
    );
    assert!(
        snapshot.role_selections.get("implementation").is_some_and(|selection| selection
            .with
            .iter()
            .any(|reference| reference.contains("selected-guidance"))),
        "the snapshot records the request's per-role selection: {:?}",
        snapshot.role_selections
    );
    cell.restart_server().await;
    // The recovered dispatch has run once the placement is `running` under
    // the new instance and the session has not been failed for its prompt.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        cell.assignment_status(&session).await.as_deref(),
        Some("running"),
        "the recovered dispatch keeps the placement running"
    );
    let run = cell.wait_run(&cell.a, &session).await;
    assert_eq!(
        run.prompt_snapshot.as_deref(),
        Some(recorded.as_str()),
        "the executor received exactly the snapshot recorded at placement"
    );
    cell.finish_run(&cell.a, &session, 0).await;
    cell.wait_assignment(&session, "succeeded").await;
    let status: String = sqlx::query_scalar("SELECT status FROM public.sessions WHERE id = $1")
        .bind(&session)
        .fetch_one(&cell.admin)
        .await
        .expect("the session's status");
    assert_eq!(status, "completed", "the recovered session completed");
    cell.finish().await;
}
