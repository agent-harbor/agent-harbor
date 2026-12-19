// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor gateway's per-organization ownership lease and the heartbeat
//! feature path, driven through the real access-point connection handler
//! ([`ah_cli::agent::access_point::handle_executor_connection`]) over mTLS
//! QUIC with real SVID certificates.
//!
//! * **Hosted (PostgreSQL).** Hosted-Tenant-Isolation Batch 11d. The catalog
//!   is migrated and converged by `ah-migrate` (`full-current`); the gateway
//!   runs as the restricted executor-gateway login, commands are enqueued by
//!   the restricted delivery-worker login, and presence is read by the
//!   restricted request login in a signed organization transaction. Two
//!   organizations each enroll an executor under one attested instance id and
//!   connect to one gateway. Each holds its own `executor_gateways` lease
//!   (`(cell_id, executor_id, org_id)`), both stay connected across lease
//!   renewals, each organization's command goes over its own connection, and
//!   one's disconnect releases only its own lease, registry entry, presence
//!   row and session routes. A `Hello` claiming another organization than its
//!   SVID's is refused before any lease is touched.
//! * **Heartbeat features (Executor-Enrollment M8.e).** A follow-up
//!   `Heartbeat` applies its `feature_health_diff` to the inventory of the
//!   connection's own organization, and a `feature_set_hash` that differs
//!   from that inventory's makes the gateway answer the heartbeat's stream
//!   with a `FeaturesReannounceRequest`; the executor's
//!   `FeaturesReannounceResponse`, on a stream of its own, replaces that
//!   organization's inventory. Both on the hosted gateway login and on the
//!   workstation's SQLite database.
//! * **The chat-history import token (HSS6).** An executor asks for it with
//!   `IssueChatHistoryImportToken` (`specs/Hub-Synced-Session-Search.md` §
//!   "How a device obtains the import token"): a workstation gateway (SQLite)
//!   and a single-owner PostgreSQL hub's gateway issue a `chat_history_import`
//!   token carrying the SVID's executor id and organization; a multi-tenant
//!   (hosted PostgreSQL) gateway, a gateway without a signing key and a
//!   per-session VM's identity are refused.
//!
//! These run on every platform: the helpers use nothing Unix-specific.

#![allow(clippy::print_stderr)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_cli::agent::access_point::{
    ExecutorConnectionContext, ExecutorRegistry, gateway_node_id, handle_executor_connection,
};
use ah_cli::agent::command_dispatch_worker;
use ah_cli::server::pull_rpc_dispatcher::{
    ExecuteAgentRequest, ExecutorEpochFence, LocalServices, serve_connection_fenced,
};
use ah_connectivity::control_messages::{
    AuthzContext, ControlMessage, FeaturesReannounceResponse, Heartbeat, Hello,
};
use ah_connectivity::install_default_crypto_provider;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureHealthDiff, FeatureName, FeatureScope,
    feature_set_hash,
};
use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};
use ah_identity_provider::PeerPolicy;
use ah_local_db::{
    AnyPool, CommandState, CommandStore, DEFAULT_CELL_ID, Database, EnqueueCommand,
    ExecutorFeaturesStore, ExecutorGatewayStore, GatewayError, PoolConfig, ServerNodeStore,
    shard_id_for,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig, PresenceScope};
use ah_rest_server::executor_routing::{
    ExecutorPullClient, ExecutorRoute, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
};
use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};
use rustls::RootCertStore;
use rustls::SignatureScheme;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as RustlsDn, Error as RustlsError};
use sqlx::Row as _;
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use tokio::sync::Mutex;
use tokio::time::timeout;

const STEP_TIMEOUT: Duration = Duration::from_secs(20);
const TRUST_DOMAIN: &str = "executors.agentharbor.test";
/// The local fleet tenant a workstation access point stamps (tenant zero).
const LOCAL_TENANT: &str = "00000000-0000-0000-0000-000000000000";
/// Longer than the access point's lease renewal interval (five seconds), so
/// every connection's lease is renewed at least once in between.
const PAST_ONE_RENEWAL: Duration = Duration::from_millis(6_500);

// ---------------------------------------------------------------------------
// Logging (one log file per test; its path is printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/cli");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let path = directory.join(format!(
            "executor-gateway-org-lease-{name}-{}.log",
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
// The executor CA, SVIDs with known serials, and the mTLS QUIC configs
// ---------------------------------------------------------------------------

struct TestCa {
    cert: Certificate,
    key: KeyPair,
}

fn generate_test_ca() -> TestCa {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "AH Gateway Lease Test CA");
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

fn executor_spiffe_id(vm_id: &str) -> String {
    format!("spiffe://{TRUST_DOMAIN}/ah/executor/{vm_id}")
}

/// An executor SVID: its certificate, key and serial (lowercase hex, the form
/// the access point resolves in `issued_svids`).
struct Svid {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    serial_hex: String,
}

/// Issue a leaf chained to `ca` with a fresh serial. `client` selects the
/// clientAuth extended key usage (an executor SVID) over serverAuth (the
/// access point's).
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
    // A positive DER integer without a leading zero byte, so the serial the
    // access point reads back is exactly these bytes.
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

/// The production `PeerPolicyClientVerifier` shape: chain verification
/// against the CA plus the executor SPIFFE-prefix allowlist.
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

fn gateway_server_config(ca: &TestCa) -> ServerConfig {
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
    ServerConfig::with_crypto(Arc::new(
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
// The gateway: the production connection handler behind one QUIC endpoint
// ---------------------------------------------------------------------------

/// One access point: its endpoint, the shared in-process structures every
/// connection handler of the gateway uses, and each handler's outcome.
struct Gateway {
    addr: SocketAddr,
    registry: ExecutorRegistry,
    presence: Arc<ExecutorPresenceRegistry>,
    router: Arc<StaticExecutorRouter>,
    outcomes: Arc<Mutex<Vec<String>>>,
    finished: Arc<AtomicU32>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl Gateway {
    /// Bind the gateway, register its node in `server_nodes` (as production
    /// `run_fleet_service` does before accepting a connection) and run
    /// `handle_executor_connection` for every connection it accepts.
    async fn start(ca: &TestCa, database: Arc<Database>, local_tenant: &str) -> Self {
        Self::start_with_recording_tokens(ca, database, local_tenant, None).await
    }

    /// [`Self::start`], issuing recording-upload tokens with `tokens`.
    async fn start_with_recording_tokens(
        ca: &TestCa,
        database: Arc<Database>,
        local_tenant: &str,
        tokens: Option<ah_rest_server::recording_upload_auth::RecordingUploadTokens>,
    ) -> Self {
        let endpoint = Endpoint::server(gateway_server_config(ca), "127.0.0.1:0".parse().unwrap())
            .expect("bind the gateway endpoint");
        let addr = endpoint.local_addr().expect("gateway address");
        ServerNodeStore::new(database.pool())
            .register(
                &gateway_node_id(),
                env!("CARGO_PKG_VERSION"),
                &addr.to_string(),
            )
            .await
            .expect("register the gateway node");
        let registry = ExecutorRegistry::new();
        let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
        let router = Arc::new(StaticExecutorRouter::new());
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(AtomicU32::new(0));
        let accept_task = {
            // As in production `run_fleet_service`: one gateway-wide context,
            // cloned into every accepted connection.
            let connection_context = ExecutorConnectionContext {
                registry: registry.clone(),
                presence: Some(presence.clone()),
                expected_tenant_id: local_tenant.to_string(),
                database: Some(database),
                executor_router: Some(router.clone()),
                // This test is about gateway lease ownership, not placement,
                // so it registers no assignable host.
                host_registry: None,
                credential_key: None,
                recording_upload_tokens: tokens,
            };
            let (outcomes, finished) = (outcomes.clone(), finished.clone());
            tokio::spawn(async move {
                while let Some(incoming) = endpoint.accept().await {
                    let Ok(connection) = incoming.await else {
                        continue;
                    };
                    let context = connection_context.clone();
                    let (outcomes, finished) = (outcomes.clone(), finished.clone());
                    tokio::spawn(async move {
                        let outcome = handle_executor_connection(connection, context).await;
                        outcomes.lock().await.push(match outcome {
                            Ok(()) => "ok".to_string(),
                            Err(error) => format!("refused: {error:#}"),
                        });
                        finished.fetch_add(1, Ordering::SeqCst);
                    });
                }
            })
        };
        Self {
            addr,
            registry,
            presence,
            router,
            outcomes,
            finished,
            accept_task,
        }
    }

    /// Wait until `count` connection handlers have returned.
    async fn wait_finished(&self, count: u32) {
        timeout(STEP_TIMEOUT, async {
            while self.finished.load(Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("connection handlers finish");
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

// ---------------------------------------------------------------------------
// The executor side: an mTLS client that says `Hello`, heartbeats and serves
// the gateway's pull-RPCs the way the enrollment daemon does
// ---------------------------------------------------------------------------

/// Pull-RPC services that count the agent runs dispatched to this executor.
struct CountingServices {
    exec_calls: Arc<AtomicU32>,
}

#[async_trait::async_trait]
impl LocalServices for CountingServices {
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
        _request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        self.exec_calls.fetch_add(1, Ordering::SeqCst);
        Ok(AgentExitPayload {
            exit_code: 0,
            stdout: "ran".to_string(),
            stderr: String::new(),
            output_files: Vec::new(),
        })
    }
}

struct Executor {
    org_id: String,
    connection: quinn::Connection,
    exec_calls: Arc<AtomicU32>,
    _endpoint: Endpoint,
    _serving: tokio::task::JoinHandle<()>,
}

/// Write one control message on a stream and finish it (the production
/// one-message-per-stream framing).
async fn write_message(send: &mut quinn::SendStream, message: &ControlMessage) -> Result<()> {
    send.write_all(&serde_json::to_vec(message)?).await?;
    send.finish().context("finish the stream")?;
    Ok(())
}

/// Read one control message to the end of the stream; `None` for a stream
/// the peer finished without writing.
async fn read_message(recv: &mut quinn::RecvStream) -> Result<Option<ControlMessage>> {
    let bytes = recv.read_to_end(1024 * 1024).await?;
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::from_slice(&bytes).context("decode a control message")?,
    ))
}

impl Executor {
    /// Connect presenting `svid`, send `Hello` as `executor_id` claiming
    /// `hello_org`, and return the `HelloAck` verdict. An authorized executor
    /// then serves the gateway's pull-RPCs on its connection.
    async fn connect(
        ca: &TestCa,
        gateway: SocketAddr,
        executor_id: &str,
        svid: &Svid,
        hello_org: &str,
        features: Vec<FeatureDescriptor>,
    ) -> (std::result::Result<Self, String>, quinn::Connection) {
        let hello = Hello::new(executor_id, AuthzContext::new(hello_org)).with_features(features);
        Self::connect_with_hello(ca, gateway, svid, hello).await
    }

    /// [`Self::connect`] sending `hello` as it is (its labels and resources
    /// included).
    async fn connect_with_hello(
        ca: &TestCa,
        gateway: SocketAddr,
        svid: &Svid,
        hello: Hello,
    ) -> (std::result::Result<Self, String>, quinn::Connection) {
        let hello_org = hello.authz_context.org_id.clone();
        let mut endpoint =
            Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
        endpoint.set_default_client_config(executor_client_config(ca, svid));
        let connection = endpoint
            .connect(gateway, "localhost")
            .expect("start the QUIC handshake")
            .await
            .expect("complete the mTLS handshake");
        let (mut send, mut recv) = connection.open_bi().await.expect("open the control stream");
        write_message(&mut send, &ControlMessage::Hello(hello))
            .await
            .expect("send Hello");
        // A refused connection can be closed before its negative HelloAck is
        // read; the gateway's own outcome says why.
        let ack = timeout(STEP_TIMEOUT, read_message(&mut recv)).await.expect("HelloAck in time");
        let verdict = match ack {
            Ok(Some(ControlMessage::HelloAck(ack))) if ack.authorized => Ok(()),
            Ok(Some(ControlMessage::HelloAck(ack))) => Err(ack.message.unwrap_or_default()),
            Ok(other) => Err(format!("expected HelloAck, got {other:?}")),
            Err(error) => Err(format!("connection closed: {error}")),
        };
        if let Err(refusal) = verdict {
            return (Err(refusal), connection);
        }
        let exec_calls = Arc::new(AtomicU32::new(0));
        let services: Arc<dyn LocalServices> = Arc::new(CountingServices {
            exec_calls: exec_calls.clone(),
        });
        let fence_db = Database::open_in_memory().await.expect("executor-local epoch store");
        let fence = ExecutorEpochFence::new(fence_db.pool().clone());
        let serving_connection = connection.clone();
        let serving = tokio::spawn(async move {
            let _keep = fence_db;
            serve_connection_fenced(serving_connection, services, fence).await;
        });
        (
            Ok(Self {
                org_id: hello_org,
                connection: connection.clone(),
                exec_calls,
                _endpoint: endpoint,
                _serving: serving,
            }),
            connection,
        )
    }

    /// Send `heartbeat` on a stream of its own and return the gateway's reply
    /// on that stream (`None`: it had nothing to ask).
    async fn heartbeat(&self, heartbeat: Heartbeat) -> Option<ControlMessage> {
        let (mut send, mut recv) =
            self.connection.open_bi().await.expect("open a heartbeat stream");
        write_message(&mut send, &ControlMessage::Heartbeat(heartbeat))
            .await
            .expect("send Heartbeat");
        timeout(STEP_TIMEOUT, read_message(&mut recv))
            .await
            .expect("the heartbeat stream ends in time")
            .expect("read the heartbeat reply")
    }

    /// Answer a `FeaturesReannounceRequest` on a stream of its own.
    async fn reannounce(&self, features: Vec<FeatureDescriptor>) {
        let (mut send, mut recv) = self.connection.open_bi().await.expect("open a reply stream");
        write_message(
            &mut send,
            &ControlMessage::FeaturesReannounceResponse(FeaturesReannounceResponse::from_features(
                features,
            )),
        )
        .await
        .expect("send FeaturesReannounceResponse");
        let _ = timeout(STEP_TIMEOUT, read_message(&mut recv)).await;
    }

    fn heartbeat_message(&self, running_tasks: usize) -> Heartbeat {
        Heartbeat::new(AuthzContext::new(self.org_id.clone()), running_tasks, 7)
    }

    fn close(&self) {
        self.connection.close(0u32.into(), b"test done");
    }
}

fn descriptor(name: &str, health: FeatureHealth) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("feature name"),
        version: "1.0.0".to_string(),
        attributes: BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health,
    }
}

fn base_features() -> Vec<FeatureDescriptor> {
    vec![
        descriptor("os.linux", FeatureHealth::Available),
        descriptor("vm.kvm", FeatureHealth::Available),
    ]
}

/// `org_id`'s stored inventory of `executor_id`, as `name=health` entries.
async fn inventory(pool: &AnyPool, executor_id: &str, org_id: &str) -> Vec<String> {
    ExecutorFeaturesStore::new(pool)
        .list_for_executor_of_org(executor_id, org_id)
        .await
        .expect("list an organization's inventory")
        .into_iter()
        .map(|feature| {
            let health = match feature.health {
                FeatureHealth::Available => "available".to_string(),
                FeatureHealth::Degraded { reason } => format!("degraded({reason})"),
                FeatureHealth::Unavailable { reason } => format!("unavailable({reason})"),
            };
            format!("{}={health}", feature.name.as_str())
        })
        .collect()
}

/// A pull client the session routes can name; the tests never dispatch on it.
struct InertPullClient;

#[async_trait::async_trait]
impl ExecutorPullClient for InertPullClient {
    async fn call(
        &self,
        _request: ah_executor_control_proto::PullRpcRequest,
    ) -> Result<ah_executor_control_proto::PullRpcResponse, PullClientError> {
        Err(PullClientError::Transport("inert".to_string()))
    }
}

// ---------------------------------------------------------------------------
// The hosted fixture: a converged catalog and the restricted logins
// ---------------------------------------------------------------------------

const GATEWAY_PASSWORD: &str = "ah_gateway_lease_test_pw";
const WORKER_PASSWORD: &str = "ah_worker_lease_test_pw";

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

/// Two organizations, one executor instance id enrolled into both, on a
/// converged hosted catalog.
struct HostedCell {
    admin: AnyPool,
    names: PgNames,
    fixture: HostedFixture,
    /// The executor-gateway login's database, as the gateway connects.
    gateway: Arc<Database>,
    /// The delivery worker, which enqueues commands.
    worker: AnyPool,
    /// The raw request login, for signed presence reads.
    request: AnyPool,
    /// The request login's URL, for a signed [`Database`] on it.
    request_url: String,
    org_a: String,
    org_b: String,
    instance_id: String,
    svid_a: Svid,
    svid_b: Svid,
}

impl HostedCell {
    async fn prepare(ca: &TestCa, label: &str) -> Self {
        let admin_url = postgres_url();
        let dbname = format!("gwlease{label}_{}", uniq());
        let admin_server = any_pool(&admin_url).await;
        sqlx::raw_sql(&format!("CREATE DATABASE {dbname}"))
            .execute(&admin_server)
            .await
            .expect("create the fixture database");
        admin_server.close().await;
        let url = url_with_database(&admin_url, &dbname);
        let mut names = PgNames::with_suffix(&uniq());
        names.schema = "public".to_string();
        let log_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/cli");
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

        let gateway_role =
            ah_local_db::hosted_executor_gateway_role(&names.worker).expect("gateway role");
        let worker_role = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("delivery worker role");
        sqlx::raw_sql(&format!(
            "ALTER ROLE {gateway_role} PASSWORD '{GATEWAY_PASSWORD}'; \
             ALTER ROLE {worker_role} LOGIN PASSWORD '{WORKER_PASSWORD}'"
        ))
        .execute(&admin)
        .await
        .expect("give the restricted logins credentials");
        let gateway = Arc::new(
            Database::connect_existing_postgres(
                &url_with_login(&url, &gateway_role, GATEWAY_PASSWORD),
                &PoolConfig::default(),
            )
            .await
            .expect("connect as the executor-gateway login"),
        );
        ah_local_db::verify_executor_gateway_database(&gateway)
            .await
            .expect("the gateway login passes the gateway's startup probe");
        let worker = any_pool(&url_with_login(&url, &worker_role, WORKER_PASSWORD)).await;
        let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
        let request = any_pool(&request_url).await;

        let suffix = uniq();
        let mut orgs = Vec::new();
        for org_label in ["a", "b"] {
            let org_id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO orgs (id, name, slug, status, plan) \
                 VALUES ($1::uuid, 'Lease Org', $2, 'active', 'team')",
            )
            .bind(&org_id)
            .bind(format!("lease-{org_label}-{suffix}"))
            .execute(&admin)
            .await
            .expect("seed an organization");
            orgs.push(org_id);
        }
        let instance_id = format!("i-0shared{}", &suffix[..10]);
        let now = chrono::Utc::now().timestamp();
        let mut svids = Vec::new();
        for org_id in &orgs {
            let svid = issue_leaf(ca, &executor_spiffe_id(&instance_id), &[], true);
            ah_local_db::IssuedSvidStore::new(&admin)
                .record_issued(&ah_local_db::IssuedSvidRow {
                    serial_hex: svid.serial_hex.clone(),
                    tenant: org_id.clone(),
                    team_id: None,
                    owner_user_id: None,
                    project: None,
                    vm_id: instance_id.clone(),
                    spiffe_id: executor_spiffe_id(&instance_id),
                    issued_at: now - 1,
                    expires_at: now + 3_600,
                    revoked_at: None,
                    session: None,
                    managed: None,
                })
                .await
                .expect("record the organization's SVID for the instance");
            svids.push(svid);
        }
        let svid_b = svids.pop().expect("org B's SVID");
        let svid_a = svids.pop().expect("org A's SVID");
        let org_b = orgs.pop().expect("org B");
        let org_a = orgs.pop().expect("org A");
        Self {
            admin,
            names,
            fixture,
            gateway,
            worker,
            request,
            request_url,
            org_a,
            org_b,
            instance_id,
            svid_a,
            svid_b,
        }
    }

    /// Every lease row of the instance, as the superuser sees it:
    /// `org=<a|b> owner=<node|-> epoch=<n> serial=<a|b|->`, in label order
    /// (the organization ids are random UUIDs, so their order is not).
    async fn leases(&self) -> Vec<String> {
        let rows = sqlx::query(
            "SELECT org_id, owner_node, epoch, svid_serial FROM executor_gateways \
             WHERE executor_id = $1 ORDER BY org_id",
        )
        .bind(&self.instance_id)
        .fetch_all(&self.admin)
        .await
        .expect("read the lease rows");
        rows.iter()
            .map(|row| {
                let org: String = row.get("org_id");
                let owner: Option<String> = row.get("owner_node");
                let epoch: i32 = row.get("epoch");
                let serial: Option<String> = row.get("svid_serial");
                format!(
                    "org={} owner={} epoch={epoch} serial={}",
                    self.label(&org),
                    if owner.as_deref() == Some(gateway_node_id().as_str()) {
                        "gateway"
                    } else if owner.is_none() {
                        "-"
                    } else {
                        "other"
                    },
                    match serial.as_deref() {
                        Some(serial) if serial == self.svid_a.serial_hex => "a",
                        Some(serial) if serial == self.svid_b.serial_hex => "b",
                        Some(_) => "other",
                        None => "-",
                    }
                )
            })
            .collect::<Vec<_>>()
            .tap_sort()
    }

    /// The lease deadlines of the instance, per organization label, in label
    /// order.
    async fn deadlines(&self) -> Vec<(String, Option<String>)> {
        let rows = sqlx::query(
            "SELECT org_id, lease_deadline FROM executor_gateways \
             WHERE executor_id = $1 ORDER BY org_id",
        )
        .bind(&self.instance_id)
        .fetch_all(&self.admin)
        .await
        .expect("read the lease deadlines");
        rows.iter()
            .map(|row| {
                (
                    self.label(&row.get::<String, _>("org_id")),
                    row.get("lease_deadline"),
                )
            })
            .collect::<Vec<_>>()
            .tap_sort()
    }

    fn label(&self, org_id: &str) -> String {
        if org_id == self.org_a {
            "a".to_string()
        } else if org_id == self.org_b {
            "b".to_string()
        } else {
            org_id.to_string()
        }
    }

    /// The instance's presence as `org_id`'s signed request transaction
    /// reads it through the presence resolver: `executor@org` per lease.
    async fn signed_presence(&self, org_id: &str) -> Vec<String> {
        let signer = test_support::org_context_signer_for_names(&self.names);
        let mut tx = ah_platform_api::security::begin_org_tx(&self.request, &signer, org_id)
            .await
            .expect("a signed organization transaction on the request login");
        let rows = sqlx::query(&format!(
            "SELECT executor_id, org_id FROM {}() ORDER BY executor_id, org_id",
            ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION
        ))
        .fetch_all(&mut *tx)
        .await
        .expect("read the presence resolver");
        let placement = ExecutorGatewayStore::list_active_for_team_on(
            &mut tx,
            DEFAULT_CELL_ID,
            org_id,
            None,
            chrono::Utc::now().timestamp(),
        )
        .await
        .expect("hosted placement's gateway read");
        tx.rollback().await.expect("end the signed read");
        let mut seen: Vec<String> = rows
            .iter()
            .map(|row| {
                let executor: String = row.get("executor_id");
                let org: String = row.get("org_id");
                format!("resolver {}@{}", self.relabel(&executor), self.label(&org))
            })
            .collect();
        seen.extend(placement.into_iter().map(|lease| {
            format!(
                "placement {}@{}",
                self.relabel(&lease.executor_id),
                self.label(&lease.org_id)
            )
        }));
        seen
    }

    fn relabel(&self, text: &str) -> String {
        text.replace(&self.instance_id, "<shared>")
    }

    /// The delivery worker enqueues `command_id` for `org_id`'s executor.
    async fn enqueue(&self, command_id: &str, org_id: &str) {
        CommandStore::new(&self.worker)
            .enqueue(&EnqueueCommand {
                command_id: command_id.to_string(),
                executor_id: self.instance_id.clone(),
                cell_id: DEFAULT_CELL_ID.to_string(),
                shard_id: shard_id_for(org_id, "session", command_id),
                org_id: org_id.to_string(),
                shard_epoch: 1,
                verb: "execute_agent".to_string(),
                payload: Some(r#"{"agent":"claude","prompt":"hi"}"#.to_string()),
                idempotent: true,
                priority: 0,
                expires_in_secs: Some(600),
            })
            .await
            .expect("the delivery worker enqueues the organization's command");
    }

    async fn command_state(&self, command_id: &str) -> Option<CommandState> {
        CommandStore::new(&self.worker)
            .state_of(command_id)
            .await
            .expect("read a command's state")
    }

    async fn release(mut self) {
        self.gateway.pool().close().await;
        self.worker.close().await;
        self.request.close().await;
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

/// Sort a collected vector in place and return it, so a listing keyed by
/// random organization ids reads in a stable (label) order.
trait TapSort {
    fn tap_sort(self) -> Self;
}

impl<T: Ord> TapSort for Vec<T> {
    fn tap_sort(mut self) -> Self {
        self.sort();
        self
    }
}

// ---------------------------------------------------------------------------
// Hosted: two organizations, one executor id, one gateway
// ---------------------------------------------------------------------------

/// Hosted-Tenant-Isolation Batch 11d. Org A and org B each enroll an executor
/// under one attested instance id and connect to ONE gateway, which runs as
/// the restricted executor-gateway login on a converged catalog.
///
/// Each holds its own lease, keyed `(cell, executor, org)` and bound to its
/// own SVID, at its own epoch; both stay connected and are renewed past a
/// renewal interval (before the lease carried the organization, org B's claim
/// re-took the one row at epoch 2 and org A's next renewal closed org A's
/// connection). The fleet registry holds both bindings and a heartbeat
/// updates only its sender's. Each organization's command is claimed by the
/// delivery path for its own connection only, runs once over it, and nothing
/// is dead-lettered. Each organization's signed presence read sees its own
/// lease only. A `Hello` that claims org B while presenting org A's SVID is
/// refused without touching any lease, and the store refuses to bind a lease
/// to an organization its SVID does not authorize. Org B's disconnect
/// releases org B's lease, registry entry, presence row and session route,
/// and leaves org A's connected, renewed and routed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn two_orgs_share_one_executor_id_on_one_hosted_gateway() {
    let mut log = TestLog::new("two-orgs-one-gateway");
    let ca = generate_test_ca();
    let cell = HostedCell::prepare(&ca, "share").await;
    let gateway = Gateway::start(&ca, cell.gateway.clone(), "unused-on-postgres").await;
    let shared = cell.instance_id.clone();
    let mut observed = Vec::new();

    let (a, _) = Executor::connect(
        &ca,
        gateway.addr,
        &shared,
        &cell.svid_a,
        &cell.org_a,
        base_features(),
    )
    .await;
    let a = a.expect("org A's executor is admitted");
    let (b, _) = Executor::connect(
        &ca,
        gateway.addr,
        &shared,
        &cell.svid_b,
        &cell.org_b,
        base_features(),
    )
    .await;
    let b = b.expect("org B's executor is admitted on the same gateway");
    observed.push(format!(
        "leases after both connect {:?}",
        cell.leases().await
    ));
    let deadlines_before = cell.deadlines().await;
    tokio::time::sleep(PAST_ONE_RENEWAL).await;
    let deadlines_after = cell.deadlines().await;
    observed.push(format!(
        "after a renewal interval: connected A={} B={}; leases {:?}; both renewed={}",
        a.connection.close_reason().is_none(),
        b.connection.close_reason().is_none(),
        cell.leases().await,
        deadlines_before.len() == 2
            && deadlines_before
                .iter()
                .zip(&deadlines_after)
                .all(|(before, after)| before.0 == after.0 && after.1 > before.1)
    ));
    let bindings: Vec<String> = gateway
        .registry
        .list_bindings()
        .await
        .into_iter()
        .map(|(executor, org)| format!("{}@{}", cell.relabel(&executor), cell.label(&org)))
        .collect::<Vec<_>>()
        .tap_sort();
    observed.push(format!("registry bindings {bindings:?}"));
    assert_eq!(
        b.heartbeat(b.heartbeat_message(3)).await,
        None,
        "nothing to re-announce"
    );
    observed.push(format!(
        "after B's heartbeat: load A={:?} B={:?}",
        gateway.registry.load_of(&shared, &cell.org_a).await,
        gateway.registry.load_of(&shared, &cell.org_b).await
    ));

    // Each organization's command goes over its own connection.
    cell.enqueue("cmd-a", &cell.org_a).await;
    cell.enqueue("cmd-b", &cell.org_b).await;
    for _ in 0..40 {
        command_dispatch_worker::drain_once(
            cell.gateway.pool(),
            &gateway.presence,
            &gateway_node_id(),
        )
        .await;
        if cell.command_state("cmd-a").await == Some(CommandState::Succeeded)
            && cell.command_state("cmd-b").await == Some(CommandState::Succeeded)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    observed.push(format!(
        "commands A={:?} B={:?}; runs A={} B={}",
        cell.command_state("cmd-a").await,
        cell.command_state("cmd-b").await,
        a.exec_calls.load(Ordering::SeqCst),
        b.exec_calls.load(Ordering::SeqCst)
    ));

    observed.push(format!(
        "signed A sees {:?}",
        cell.signed_presence(&cell.org_a).await
    ));
    observed.push(format!(
        "signed B sees {:?}",
        cell.signed_presence(&cell.org_b).await
    ));

    // A forged claim: org A's SVID, a Hello naming org B.
    let (forged, forged_connection) = Executor::connect(
        &ca,
        gateway.addr,
        &shared,
        &cell.svid_a,
        &cell.org_b,
        base_features(),
    )
    .await;
    forged_connection.close(0u32.into(), b"refused");
    gateway.wait_finished(1).await;
    let forged_outcome = gateway.outcomes.lock().await.first().cloned().unwrap_or_default();
    observed.push(format!(
        "forged Hello (org A's SVID claiming org B): admitted={}; gateway {}",
        forged.is_ok(),
        forged_outcome.replace(&cell.org_b, "<b>").replace(&cell.org_a, "<a>")
    ));
    observed.push(format!(
        "leases after the forged Hello {:?}",
        cell.leases().await
    ));
    let forged_store = ExecutorGatewayStore::new(cell.gateway.pool())
        .claim_authorized(
            DEFAULT_CELL_ID,
            &shared,
            &cell.org_b,
            "forger",
            300,
            &cell.svid_a.serial_hex,
        )
        .await;
    observed.push(format!(
        "store binds org B's lease to org A's SVID: {}",
        match forged_store {
            Err(GatewayError::SvidNotForLease { .. }) => "refused".to_string(),
            other => format!("{other:?}"),
        }
    ));

    // Routes of both organizations' sessions under the shared id.
    let client: Arc<dyn ExecutorPullClient> = Arc::new(InertPullClient);
    gateway
        .router
        .set_executor_route_with_tenant(
            "sess-a",
            shared.clone(),
            cell.org_a.clone(),
            client.clone(),
        )
        .await;
    gateway
        .router
        .set_executor_route_with_tenant("sess-b", shared.clone(), cell.org_b.clone(), client)
        .await;

    // Org B's executor disconnects.
    b.close();
    gateway.wait_finished(2).await;
    let route = |session: &'static str| {
        let router = gateway.router.clone();
        async move {
            matches!(
                router.route_session(session).await,
                Some(ExecutorRoute::Executor { .. })
            )
        }
    };
    observed.push(format!(
        "after B disconnects: leases {:?}; bindings {:?}; presence A={:?} B={:?}; routes A={} B={}",
        cell.leases().await,
        gateway.registry.list_bindings().await.len(),
        gateway
            .presence
            .snapshot_in(&shared, &PresenceScope::org(cell.org_a.clone()))
            .await
            .map(|record| record.state.presence),
        gateway
            .presence
            .snapshot_in(&shared, &PresenceScope::org(cell.org_b.clone()))
            .await
            .map(|record| record.state.presence),
        route("sess-a").await,
        route("sess-b").await
    ));
    let deadline_of_a = |deadlines: Vec<(String, Option<String>)>| {
        deadlines
            .into_iter()
            .find(|(label, _)| label == "a")
            .and_then(|(_, deadline)| deadline)
    };
    let a_deadline = deadline_of_a(cell.deadlines().await);
    tokio::time::sleep(PAST_ONE_RENEWAL).await;
    observed.push(format!(
        "org A still connected={} and renewed={}",
        a.connection.close_reason().is_none(),
        a_deadline.is_some() && deadline_of_a(cell.deadlines().await) > a_deadline
    ));
    observed.push(format!(
        "handler outcomes {:?}",
        gateway.outcomes.lock().await.len()
    ));

    let observed: Vec<String> = observed.into_iter().map(|line| cell.relabel(&line)).collect();
    log.record(format!("observed={observed:#?}"));
    a.close();
    gateway.wait_finished(3).await;
    drop(gateway);
    cell.release().await;

    assert_eq!(
        observed,
        vec![
            "leases after both connect [\"org=a owner=gateway epoch=1 serial=a\", \
             \"org=b owner=gateway epoch=1 serial=b\"]"
                .to_string(),
            "after a renewal interval: connected A=true B=true; leases \
             [\"org=a owner=gateway epoch=1 serial=a\", \"org=b owner=gateway epoch=1 serial=b\"]; \
             both renewed=true"
                .to_string(),
            "registry bindings [\"<shared>@a\", \"<shared>@b\"]".to_string(),
            "after B's heartbeat: load A=Some((0, 10)) B=Some((3, 7))".to_string(),
            "commands A=Some(Succeeded) B=Some(Succeeded); runs A=1 B=1".to_string(),
            "signed A sees [\"resolver <shared>@a\", \"placement <shared>@a\"]".to_string(),
            "signed B sees [\"resolver <shared>@b\", \"placement <shared>@b\"]".to_string(),
            "forged Hello (org A's SVID claiming org B): admitted=false; gateway refused: \
             tenant validation failed: tenant mismatch: expected <a>, got <b>"
                .to_string(),
            "leases after the forged Hello [\"org=a owner=gateway epoch=1 serial=a\", \
             \"org=b owner=gateway epoch=1 serial=b\"]"
                .to_string(),
            "store binds org B's lease to org A's SVID: refused".to_string(),
            "after B disconnects: leases [\"org=a owner=gateway epoch=1 serial=a\", \
             \"org=b owner=- epoch=1 serial=-\"]; bindings 1; presence A=Some(Available) B=None; \
             routes A=true B=false"
                .to_string(),
            "org A still connected=true and renewed=true".to_string(),
            "handler outcomes 2".to_string(),
        ],
        "two organizations' executors under one id must hold, renew and release their own \
         leases on one gateway, and receive only their own organization's commands"
    );
}

/// Executor-Enrollment M8.e on the hosted gateway login. Org A and org B
/// advertise the same inventory under one instance id. Org A's heartbeat
/// carries a health diff (`vm.kvm` degraded) and the hash of its inventory
/// after that diff: the gateway applies the diff to org A's rows only, the
/// hashes then agree and nothing is re-announced. Org A's next heartbeat
/// carries the hash of a changed inventory: the gateway answers it with a
/// `FeaturesReannounceRequest`, org A replies with its full inventory, and
/// the gateway replaces org A's rows only. A later heartbeat with the new
/// hash is quiet. Org B's inventory is untouched throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn hosted_heartbeat_diff_and_reannounce_touch_only_their_own_org() {
    let mut log = TestLog::new("hosted-heartbeat-features");
    let ca = generate_test_ca();
    let cell = HostedCell::prepare(&ca, "beat").await;
    let gateway = Gateway::start(&ca, cell.gateway.clone(), "unused-on-postgres").await;
    let shared = cell.instance_id.clone();
    let pool = cell.gateway.pool().clone();
    let (a, _) = Executor::connect(
        &ca,
        gateway.addr,
        &shared,
        &cell.svid_a,
        &cell.org_a,
        base_features(),
    )
    .await;
    let a = a.expect("org A's executor is admitted");
    let (b, _) = Executor::connect(
        &ca,
        gateway.addr,
        &shared,
        &cell.svid_b,
        &cell.org_b,
        base_features(),
    )
    .await;
    let b = b.expect("org B's executor is admitted");

    let observed = exercise_heartbeat_features(&a, &pool, &shared, &cell.org_a, |pool| {
        let (pool, shared, org_b) = (pool.clone(), shared.clone(), cell.org_b.clone());
        async move { inventory(&pool, &shared, &org_b).await }
    })
    .await;
    log.record(format!("observed={observed:#?}"));
    a.close();
    b.close();
    gateway.wait_finished(2).await;
    drop(gateway);
    cell.release().await;
    assert_eq!(
        observed,
        expected_heartbeat_observations(true),
        "a heartbeat must update and re-announce only its own organization's inventory"
    );
}

/// Drive the M8.e heartbeat path for `executor` (whose stored inventory is
/// [`base_features`]) and record what the gateway did. `other` reads the
/// inventory that must never change (another organization's under the same
/// id), when there is one.
async fn exercise_heartbeat_features<F, Fut>(
    executor: &Executor,
    pool: &AnyPool,
    executor_id: &str,
    org_id: &str,
    other: F,
) -> Vec<String>
where
    F: Fn(&AnyPool) -> Fut,
    Fut: std::future::Future<Output = Vec<String>>,
{
    let mut observed = Vec::new();
    let kvm = FeatureName::new("vm.kvm").expect("feature name");
    let degraded = FeatureHealth::Degraded {
        reason: "kvm module unloaded".to_string(),
    };
    let after_diff = vec![
        descriptor("os.linux", FeatureHealth::Available),
        descriptor("vm.kvm", degraded.clone()),
    ];
    // 1. A health diff, with the hash of the inventory it produces.
    let reply = executor
        .heartbeat(
            executor
                .heartbeat_message(0)
                .with_health_diff(FeatureHealthDiff::new().with_change(kvm, degraded))
                .with_feature_set_hash(feature_set_hash(&after_diff)),
        )
        .await;
    observed.push(format!(
        "diff heartbeat reply={}; own={:?}; other={:?}",
        render_reply(reply),
        inventory(pool, executor_id, org_id).await,
        other(pool).await
    ));
    // 2. A hash that matches no stored inventory: the executor's set changed.
    let changed = vec![
        descriptor("gpu.cuda", FeatureHealth::Available),
        descriptor("os.linux", FeatureHealth::Available),
    ];
    let reply = executor
        .heartbeat(executor.heartbeat_message(0).with_feature_set_hash(feature_set_hash(&changed)))
        .await;
    observed.push(format!("drifted heartbeat reply={}", render_reply(reply)));
    executor.reannounce(changed.clone()).await;
    let expected = vec![
        "gpu.cuda=available".to_string(),
        "os.linux=available".to_string(),
    ];
    let deadline = Instant::now() + STEP_TIMEOUT;
    while inventory(pool, executor_id, org_id).await != expected && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    observed.push(format!(
        "after the re-announce: own={:?}; other={:?}",
        inventory(pool, executor_id, org_id).await,
        other(pool).await
    ));
    // 3. The hashes agree again.
    let reply = executor
        .heartbeat(executor.heartbeat_message(0).with_feature_set_hash(feature_set_hash(&changed)))
        .await;
    observed.push(format!("matching heartbeat reply={}", render_reply(reply)));
    observed
}

fn render_reply(reply: Option<ControlMessage>) -> String {
    match reply {
        None => "none".to_string(),
        Some(ControlMessage::FeaturesReannounceRequest(request)) => {
            format!("FeaturesReannounceRequest({})", request.reason)
        }
        Some(other) => format!("{other:?}"),
    }
}

fn expected_heartbeat_observations(with_other: bool) -> Vec<String> {
    let other = if with_other {
        "[\"os.linux=available\", \"vm.kvm=available\"]"
    } else {
        "[]"
    };
    vec![
        format!(
            "diff heartbeat reply=none; own=[\"os.linux=available\", \
             \"vm.kvm=degraded(kvm module unloaded)\"]; other={other}"
        ),
        "drifted heartbeat reply=FeaturesReannounceRequest(hash_mismatch)".to_string(),
        format!(
            "after the re-announce: own=[\"gpu.cuda=available\", \"os.linux=available\"]; \
             other={other}"
        ),
        "matching heartbeat reply=none".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// The workstation access point (SQLite)
// ---------------------------------------------------------------------------

async fn local_database() -> (Arc<Database>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!(
        "sqlite:{}",
        dir.path().join("access_point.sqlite").display()
    );
    let database = Database::open(&url, &PoolConfig::default()).await.expect("open SQLite");
    (Arc::new(database), dir)
}

/// Executor-Enrollment M8.e verification `feature_health_diff_in_place`, on
/// the workstation access point: a heartbeat's diff updates only the named
/// feature's health in place, the gateway recomputes the hash, and nothing is
/// re-announced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn feature_health_diff_in_place() {
    let mut log = TestLog::new("feature-health-diff-in-place");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-local"), &[], true);
    let (executor, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-local",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the local executor is admitted");
    let kvm = FeatureName::new("vm.kvm").expect("feature name");
    let degraded = FeatureHealth::Degraded {
        reason: "kvm module unloaded".to_string(),
    };
    let after = vec![
        descriptor("os.linux", FeatureHealth::Available),
        descriptor("vm.kvm", degraded.clone()),
    ];
    let reply = executor
        .heartbeat(
            executor
                .heartbeat_message(0)
                .with_health_diff(FeatureHealthDiff::new().with_change(kvm, degraded))
                .with_feature_set_hash(feature_set_hash(&after)),
        )
        .await;
    let stored = inventory(database.pool(), "exec-local", LOCAL_TENANT).await;
    let hash = ExecutorFeaturesStore::new(database.pool())
        .get_feature_set_hash_of_org("exec-local", LOCAL_TENANT)
        .await
        .expect("the stored hash");
    let observed = format!(
        "reply={} stored={stored:?} hash_recomputed={}",
        render_reply(reply),
        hash == Some(feature_set_hash(&after))
    );
    log.record(&observed);
    executor.close();
    gateway.wait_finished(1).await;
    assert_eq!(
        observed,
        "reply=none stored=[\"os.linux=available\", \"vm.kvm=degraded(kvm module unloaded)\"] \
         hash_recomputed=true",
        "the diff must update vm.kvm in place without a re-announce"
    );
}

/// Executor-Enrollment M8.e verification `heartbeat_hash_mismatch_triggers_reannounce`,
/// on the workstation access point: a heartbeat whose hash diverges from the
/// stored inventory's is answered with a `FeaturesReannounceRequest`, the
/// executor's reply replaces the inventory, and subsequent heartbeats match.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn heartbeat_hash_mismatch_triggers_reannounce() {
    let mut log = TestLog::new("heartbeat-hash-mismatch-triggers-reannounce");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-local"), &[], true);
    let (executor, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-local",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the local executor is admitted");
    let observed = exercise_heartbeat_features(
        &executor,
        database.pool(),
        "exec-local",
        LOCAL_TENANT,
        |_| async { Vec::new() },
    )
    .await;
    log.record(format!("observed={observed:#?}"));
    executor.close();
    gateway.wait_finished(1).await;
    assert_eq!(
        observed,
        expected_heartbeat_observations(false),
        "a diverging hash must re-announce and the reply must replace the inventory"
    );
}

/// The workstation access point keys its lease by the local fleet's tenant:
/// it holds the lease while the executor is connected, renews it, and
/// releases it on disconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn local_gateway_leases_by_the_fleet_tenant_and_releases_on_disconnect() {
    let mut log = TestLog::new("local-lease");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-local"), &[], true);
    let (executor, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-local",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the local executor is admitted");
    let store = ExecutorGatewayStore::new(database.pool());
    let lease = |label: &'static str| {
        let store = ExecutorGatewayStore::new(database.pool());
        async move {
            let lease = store
                .get(DEFAULT_CELL_ID, "exec-local", LOCAL_TENANT)
                .await
                .expect("read the local lease");
            format!(
                "{label}: {:?}",
                lease.map(|lease| (
                    lease.owner_node.is_some(),
                    lease.epoch,
                    lease.svid_serial.is_some(),
                    lease.lease_deadline
                ))
            )
        }
    };
    let held = lease("held").await;
    let first_deadline = store
        .get(DEFAULT_CELL_ID, "exec-local", LOCAL_TENANT)
        .await
        .expect("read the lease")
        .and_then(|lease| lease.lease_deadline);
    tokio::time::sleep(PAST_ONE_RENEWAL).await;
    let renewed = store
        .get(DEFAULT_CELL_ID, "exec-local", LOCAL_TENANT)
        .await
        .expect("read the lease")
        .and_then(|lease| lease.lease_deadline)
        > first_deadline;
    executor.close();
    gateway.wait_finished(1).await;
    let released = lease("released").await;
    log.record(format!("{held}\nrenewed={renewed}\n{released}"));
    assert!(
        held.starts_with("held: Some((true, 1, true, Some("),
        "{held}"
    );
    assert!(renewed, "the live lease is renewed");
    assert_eq!(released, "released: Some((false, 1, false, None))");
}

/// A live connection's SVID is re-checked against the issuance store on the
/// workstation access point too (Executor-Enrollment §6.7.1, Batch K1): once
/// the serial the executor presented is revoked, the gateway closes the
/// connection within one periodic re-check, without waiting for a reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn a_local_gateway_closes_a_revoked_svids_live_connection() {
    let mut log = TestLog::new("local-revoked-live-connection");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-revoked"), &[], true);
    let now = chrono::Utc::now().timestamp();
    ah_local_db::IssuedSvidStore::new(database.pool())
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: svid.serial_hex.clone(),
            tenant: LOCAL_TENANT.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: "exec-revoked".to_string(),
            spiffe_id: executor_spiffe_id("exec-revoked"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's SVID as the local enrollment service does");
    let (executor, connection) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-revoked",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the local executor is admitted while its SVID is active");
    let revoked = ah_local_db::IssuedSvidStore::new(database.pool())
        .revoke_by_serial(&svid.serial_hex, chrono::Utc::now().timestamp())
        .await
        .expect("revoke the serial");
    let started = Instant::now();
    let closed = timeout(PAST_ONE_RENEWAL, connection.closed()).await.is_ok();
    log.record(format!(
        "revoked={revoked} closed={closed} after {:?}",
        started.elapsed()
    ));
    executor.close();
    gateway.wait_finished(1).await;
    assert_eq!(revoked, 1, "the serial was active");
    assert!(
        closed,
        "the local gateway must close a live connection whose SVID was revoked"
    );
}

/// What an executor observes when it opens a connection presenting `svid` and
/// sends `first` (raw bytes) as its first control message: the gateway's
/// answer on the control stream (`refused: <message>`, `accepted` or `none`)
/// and how the connection then closed, rendered by the executor's own
/// [`ah_connectivity::quic_close`] description.
async fn observe_first_message(
    ca: &TestCa,
    gateway: SocketAddr,
    svid: &Svid,
    first: Vec<u8>,
) -> String {
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
    endpoint.set_default_client_config(executor_client_config(ca, svid));
    let connection = endpoint
        .connect(gateway, "localhost")
        .expect("start the QUIC handshake")
        .await
        .expect("complete the mTLS handshake");
    let (mut send, mut recv) = connection.open_bi().await.expect("open the control stream");
    send.write_all(&first).await.expect("send the first control message");
    send.finish().expect("finish the control stream");
    let answer = match timeout(STEP_TIMEOUT, read_message(&mut recv)).await {
        Ok(Ok(Some(ControlMessage::HelloAck(ack)))) if ack.authorized => "accepted".to_string(),
        Ok(Ok(Some(ControlMessage::HelloAck(ack)))) => {
            format!("refused: {}", ack.message.unwrap_or_default())
        }
        Ok(Ok(Some(other))) => format!("unexpected {other:?}"),
        Ok(Ok(None)) | Ok(Err(_)) => "none".to_string(),
        Err(_) => "no answer in time".to_string(),
    };
    let close = match timeout(STEP_TIMEOUT, connection.closed()).await {
        Ok(error) => ah_connectivity::quic_close::describe_connection_error(&error).to_string(),
        Err(_) => "still open".to_string(),
    };
    format!("{answer} | {close}")
}

/// What [`observe_first_message`] must see for `refusal`: `answer`, then the
/// close with the refusal's own code, name and fixed reason.
fn refused_with(answer: &str, refusal: ah_connectivity::control_messages::HelloRefusal) -> String {
    format!(
        "{answer} | quic application_closed code={:#x} ({}) reason=\"{}\"",
        refusal.close_code(),
        refusal.name(),
        refusal.close_reason()
    )
}

/// Regression (Executor-Enrollment §4.2.1): every way the gateway refuses a
/// `Hello` that can be driven in-process closes the connection with the
/// application close code naming that refusal and its fixed reason, and a
/// refusal that answers with a `HelloAck` delivers it before the close.
///
/// The gateway used to answer at most with the `HelloAck`, then return an
/// error and drop the connection, which closes it with code 0 and no reason:
/// an executor failing its handshake thousands of times a day could not say
/// which refusal it met. Each case runs against the production connection
/// handler on the workstation (SQLite) access point.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn a_refused_hello_closes_with_the_code_naming_the_refusal() {
    use ah_connectivity::control_messages::{HELLO_ACK_SVID_NOT_ACTIVE, HelloRefusal};
    let mut log = TestLog::new("refused-hello-close-codes");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let hello = |executor_id: &str, org: &str| {
        serde_json::to_vec(&ControlMessage::Hello(Hello::new(
            executor_id,
            AuthzContext::new(org),
        )))
        .expect("encode Hello")
    };
    let now = chrono::Utc::now().timestamp();

    // An SVID whose issuance row is revoked.
    let revoked = issue_leaf(&ca, &executor_spiffe_id("exec-revoked"), &[], true);
    ah_local_db::IssuedSvidStore::new(database.pool())
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: revoked.serial_hex.clone(),
            tenant: LOCAL_TENANT.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: "exec-revoked".to_string(),
            spiffe_id: executor_spiffe_id("exec-revoked"),
            issued_at: now - 10,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the SVID");
    let revocations = ah_local_db::IssuedSvidStore::new(database.pool())
        .revoke_by_serial(&revoked.serial_hex, now)
        .await
        .expect("revoke the SVID");
    assert_eq!(revocations, 1, "the SVID must have been active");

    // An executor whose lease another live gateway node holds.
    let other_node = format!("other-gateway-{}", uniq());
    ServerNodeStore::new(database.pool())
        .register(&other_node, env!("CARGO_PKG_VERSION"), "127.0.0.1:1")
        .await
        .expect("register the other gateway node");
    let held = ExecutorGatewayStore::new(database.pool())
        .claim(DEFAULT_CELL_ID, "exec-held", LOCAL_TENANT, &other_node, 600)
        .await
        .expect("the other gateway claims the lease");
    assert!(held.claimed, "the other gateway must hold the lease");

    let cases: Vec<(&str, Svid, Vec<u8>, String)> = vec![
        (
            "tenant mismatch",
            issue_leaf(&ca, &executor_spiffe_id("exec-tenant"), &[], true),
            hello("exec-tenant", "other-org"),
            refused_with(
                &format!(
                    "refused: tenant validation failed: tenant mismatch: expected \
                     {LOCAL_TENANT}, got other-org"
                ),
                HelloRefusal::TenantMismatch,
            ),
        ),
        (
            "first message is not a Hello",
            issue_leaf(&ca, &executor_spiffe_id("exec-heartbeat"), &[], true),
            serde_json::to_vec(&ControlMessage::Heartbeat(Heartbeat::new(
                AuthzContext::new(LOCAL_TENANT),
                0,
                1,
            )))
            .expect("encode Heartbeat"),
            refused_with("none", HelloRefusal::NotHello),
        ),
        (
            "unreadable first message",
            issue_leaf(&ca, &executor_spiffe_id("exec-garbage"), &[], true),
            b"this is not a control message".to_vec(),
            refused_with("none", HelloRefusal::Unreadable),
        ),
        (
            "impersonation",
            issue_leaf(&ca, &executor_spiffe_id("exec-impostor"), &[], true),
            hello("exec-victim", LOCAL_TENANT),
            refused_with(
                "refused: executor_id 'exec-victim' does not match verified SVID identity \
                 'exec-impostor'",
                HelloRefusal::Impersonation,
            ),
        ),
        (
            "inactive SVID",
            revoked,
            hello("exec-revoked", LOCAL_TENANT),
            refused_with(
                &format!("refused: {HELLO_ACK_SVID_NOT_ACTIVE}"),
                HelloRefusal::SvidNotActive,
            ),
        ),
        (
            "gateway claim held elsewhere",
            issue_leaf(&ca, &executor_spiffe_id("exec-held"), &[], true),
            hello("exec-held", LOCAL_TENANT),
            refused_with(
                "refused: executor connection is owned by another gateway",
                HelloRefusal::GatewayClaimHeld,
            ),
        ),
    ];

    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for (label, svid, first, want) in cases {
        let seen = observe_first_message(&ca, gateway.addr, &svid, first).await;
        log.record(format!("{label}: {seen}"));
        observed.push(format!("{label}: {seen}"));
        expected.push(format!("{label}: {want}"));
    }
    gateway
        .wait_finished(u32::try_from(observed.len()).expect("a handful of cases"))
        .await;
    let outcomes = gateway.outcomes.lock().await.clone();
    log.record(format!("outcomes={outcomes:#?}"));
    assert_eq!(
        observed, expected,
        "each refusal must deliver its HelloAck (if any) and then close with its own code"
    );
    assert!(
        outcomes.iter().all(|outcome| outcome.starts_with("refused: ")),
        "every connection must have been refused: {outcomes:?}"
    );
    assert!(gateway.registry.list_ids().await.is_empty());
}

/// Ask the gateway, over `connection`, for `message`'s answer on a stream of
/// its own.
async fn ask(connection: &quinn::Connection, message: &ControlMessage) -> Option<ControlMessage> {
    let (mut send, mut recv) = connection.open_bi().await.expect("open a request stream");
    write_message(&mut send, message).await.expect("send the request");
    timeout(STEP_TIMEOUT, read_message(&mut recv))
        .await
        .expect("the gateway answers in time")
        .expect("read the answer")
}

/// A session-scoped identity (a per-session VM's; Executor-Enrollment §3.1.1)
/// is issued a recording-upload token for its own session only, even for
/// another session placed on the same executor id, and never a session-import
/// token; the workstation access point applies the same scope as a hosted
/// gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn a_session_scoped_identity_gets_tokens_only_for_its_own_session() {
    use ah_connectivity::control_messages::{
        IssueChatHistoryImportToken, IssueRecordingUploadToken, IssueSessionImportToken,
    };
    let mut log = TestLog::new("session-scoped-tokens");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start_with_recording_tokens(
        &ca,
        database.clone(),
        LOCAL_TENANT,
        Some(ah_rest_server::recording_upload_auth::RecordingUploadTokens::ephemeral()),
    )
    .await;
    let executor_id = "vm-session-exec";
    let svid = issue_leaf(&ca, &executor_spiffe_id(executor_id), &[], true);
    let now = chrono::Utc::now().timestamp();
    ah_local_db::IssuedSvidStore::new(database.pool())
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: svid.serial_hex.clone(),
            tenant: LOCAL_TENANT.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: executor_spiffe_id(executor_id),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: Some(ah_local_db::SvidSessionScope {
                session_id: "vm-own".to_string(),
                lease_id: None,
                deadline: None,
            }),
            managed: None,
        })
        .await
        .expect("record the VM's session-scoped SVID");
    // Both sessions are placed on the executor id, so only the scope tells
    // them apart.
    for session in ["vm-own", "vm-other"] {
        sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
            .bind(session)
            .bind("2026-10-26T00:00:00Z")
            .execute(database.pool())
            .await
            .expect("seed a session");
        ah_local_db::HostedExecutorAssignmentStore::new(database.pool())
            .assign(ah_local_db::NewHostedExecutorAssignment {
                session_id: session,
                org_id: LOCAL_TENANT,
                team_id: None,
                executor_id,
                executor_session_id: session,
                command_id: &format!("command-{session}"),
                request_payload: "{}",
            })
            .await
            .expect("place the session on the executor");
    }
    let (executor, connection) = Executor::connect(
        &ca,
        gateway.addr,
        executor_id,
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the VM is admitted");
    let token_for = |session: &str| {
        ControlMessage::IssueRecordingUploadToken(IssueRecordingUploadToken {
            session_id: session.to_string(),
        })
    };
    let own = ask(&connection, &token_for("vm-own")).await;
    let other = ask(&connection, &token_for("vm-other")).await;
    let import = ask(
        &connection,
        &ControlMessage::IssueSessionImportToken(IssueSessionImportToken {}),
    )
    .await;
    let chat_import = ask(
        &connection,
        &ControlMessage::IssueChatHistoryImportToken(IssueChatHistoryImportToken {}),
    )
    .await;
    let issued = |answer: &Option<ControlMessage>| {
        matches!(answer, Some(ControlMessage::RecordingUploadTokenIssued(_)))
    };
    log.record(format!(
        "own={} other={} import={} chat_import={chat_import:?}",
        issued(&own),
        issued(&other),
        issued(&import)
    ));
    executor.close();
    gateway.wait_finished(1).await;
    assert!(issued(&own), "the VM's own session gets its token: {own:?}");
    assert!(
        !issued(&other),
        "another session's recording token must not be issued to a per-session VM"
    );
    assert!(!issued(&import), "a per-session VM imports no sessions");
    assert!(
        matches!(
            chat_import,
            Some(ControlMessage::RecordingUploadTokenRefused(_))
        ),
        "a per-session VM serves an agent session, which must not write the owner's chat \
         history: {chat_import:?}"
    );
}

/// The executor side of the long-running-daemon test: dial the gateway with
/// whatever identity the enrollment's identity directory holds at that moment,
/// as the production connector loads it, counting the dials.
struct IdentityDirConnector {
    identity_dir: std::path::PathBuf,
    ca: CertificateDer<'static>,
    gateway: SocketAddr,
    dials: Arc<AtomicU32>,
    /// While set, every dial fails as a saturated hub's would.
    blocked: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::Connector for IdentityDirConnector {
    async fn connect(
        &self,
        _entry: &ah_enroll_config::EnrollmentEntry,
    ) -> anyhow::Result<quinn::Connection> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        anyhow::ensure!(
            !self.blocked.load(Ordering::SeqCst),
            "the hub is not accepting connections"
        );
        let cert = std::fs::read_to_string(self.identity_dir.join("cert.pem"))?;
        let key = std::fs::read_to_string(self.identity_dir.join("key.pem"))?;
        let cert_der =
            rustls_pemfile::certs(&mut cert.as_bytes()).next().context("a certificate")??;
        let key_der = rustls_pemfile::private_key(&mut key.as_bytes())?.context("a key")?;
        let mut roots = RootCertStore::empty();
        roots.add(self.ca.clone())?;
        let mut crypto = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![cert_der], key_der)?;
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap())?;
        endpoint.set_default_client_config(ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(crypto)?,
        )));
        Ok(endpoint.connect(self.gateway, "localhost")?.await?)
    }
}

/// Run a [`LocalDaemon`] test on a runtime of its own, shut down before the
/// environment is put back: the pool's connection tasks resolve the daemon
/// database from `AH_DAEMON_DB_PATH` for as long as they run, and one still
/// running once the environment was restored opened the developer's.
fn run_local_daemon_test(body: impl std::future::Future<Output = ()>) {
    let _env = env_snapshot::EnvSnapshot::take();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("the test's runtime");
    runtime.block_on(body);
    runtime.shutdown_timeout(Duration::from_secs(10));
}

/// A workstation hub (SQLite) with the production local gateway and its
/// enrollment endpoint, and the production enrollment pool running one
/// bootstrap-redeemed enrollment against it: a personal or BYO executor, as
/// its daemon runs it. SVIDs the hub issues live `svid_ttl_secs`.
///
/// The pool keeps its executor-local durable state (the epoch fence and
/// command journal) in the daemon database it resolves itself, which
/// [`LocalDaemon::start`] points into the state directory with
/// `AH_DAEMON_DB_PATH`: a test that starts one is `serial(env)` and runs
/// through [`run_local_daemon_test`].
struct LocalDaemon {
    gateway: Gateway,
    database: Arc<Database>,
    rest_task: tokio::task::JoinHandle<()>,
    executor_id: String,
    identity_dir: std::path::PathBuf,
    first_serial: String,
    pool: ah_cli::server::enrollment_pool::EnrollmentPool,
    dials: Arc<AtomicU32>,
    /// Refuses the daemon's dials while set ([`IdentityDirConnector`]).
    blocked: Arc<AtomicBool>,
    /// The database and state directories, removed when dropped.
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

impl LocalDaemon {
    async fn start(label: &str, svid_ttl_secs: i64) -> Self {
        Self::start_with(label, svid_ttl_secs, false).await
    }

    /// [`Self::start`], with the daemon's dials refused from the start when
    /// `blocked` (until the test clears [`LocalDaemon::blocked`]).
    async fn start_with(label: &str, svid_ttl_secs: i64, blocked: bool) -> Self {
        use ah_rest_server::enrollment::EnrollmentService;
        use ah_rest_server::enrollment::iid::{AwsIidVerifier, GenericIidVerifier};
        use ah_rest_server::enrollment::svid::SvidIssuer;
        use ah_rest_server::enrollment::tokens::{BootstrapTokenIssuer, BootstrapTokenScope};
        use ah_rest_server::mock_dependencies::MockServerDependencies;
        use ah_rest_server::{DeploymentMode, Server, ServerConfig as RestConfig};

        let ca = generate_test_ca();
        let (database, db_dir) = local_database().await;
        let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;

        // The workstation hub's enrollment endpoint, on the gateway's store.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let rest_addr = listener.local_addr().expect("the port");
        drop(listener);
        let rest_config = RestConfig {
            bind_addr: rest_addr,
            deployment_mode: DeploymentMode::SingleUser,
            ..Default::default()
        };
        let mut state = MockServerDependencies::new(rest_config.clone())
            .await
            .expect("mock dependencies")
            .into_state();
        let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
            b"local-daemon-hub-secret".to_vec(),
        ));
        state.enrollment_service = Some(EnrollmentService {
            token_issuer: token_issuer.clone(),
            svid_issuer: Arc::new(
                SvidIssuer::from_pem_materials(&ca.cert.pem(), &ca.key.serialize_pem())
                    .expect("the hub's executor CA"),
            ),
            aws_iid_verifier: Arc::new(AwsIidVerifier::new()),
            gcp_iid_verifier: Arc::new(GenericIidVerifier::new()),
            azure_iid_verifier: Arc::new(GenericIidVerifier::new()),
            oci_iid_verifier: Arc::new(GenericIidVerifier::new()),
            k8s_token_verifier: Arc::new(GenericIidVerifier::new()),
            nomad_workload_verifier: Arc::new(GenericIidVerifier::new()),
            db: database.clone(),
            trust_domain: TRUST_DOMAIN.to_string(),
            svid_lifetime_secs: Some(svid_ttl_secs),
        });
        let rest = Server::with_state(rest_config, state).await.expect("the hub's REST server");
        let rest_task = tokio::spawn(async move {
            let _ = rest.run().await;
        });
        let base = format!("http://{rest_addr}");
        let http = reqwest::Client::new();
        timeout(STEP_TIMEOUT, async {
            while !http
                .get(format!("{base}/api/v1/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the hub's REST server comes up");

        // The bootstrap redemption, as the daemon's first connect performs it,
        // leaves the identity directory and the persisted bootstrap identity.
        let executor_id = format!("{label}-{}", uniq());
        let minted = token_issuer
            .mint(BootstrapTokenScope {
                vm_id: executor_id.clone(),
                org_id: LOCAL_TENANT.to_string(),
                team_id: None,
                owner_user_id: None,
                project_id: None,
                session: None,
                feature_set_hint: Vec::new(),
                expires_at: None,
                managed: None,
            })
            .expect("mint the daemon's bootstrap token");
        let enrolled: serde_json::Value = http
            .post(format!("{base}/api/v1/executors/enroll"))
            .json(&serde_json::json!({
                "method": "jwt_token",
                "proof": { "token": minted.token },
                "vm_id": executor_id,
            }))
            .send()
            .await
            .expect("redeem the bootstrap token")
            .json()
            .await
            .expect("the enrollment response");
        let state_dir = tempfile::tempdir().expect("the daemon's state directory");
        // Without it the pool opened the developer's own daemon database.
        std::env::set_var("AH_DAEMON_DB_PATH", state_dir.path().join("daemon.sqlite"));
        let daemon_dir = state_dir.path().join("enrollment-daemon");
        let identity_dir = daemon_dir.join("local");
        std::fs::create_dir_all(&identity_dir).expect("the identity directory");
        for (file, field) in [
            ("cert.pem", "cert_pem"),
            ("key.pem", "key_pem"),
            ("ca.pem", "ca_cert_pem"),
        ] {
            std::fs::write(
                identity_dir.join(file),
                enrolled[field].as_str().unwrap_or_else(|| panic!("{field}: {enrolled}")),
            )
            .expect("write the identity");
        }
        let bootstrap = daemon_dir.join("bootstrap.json");
        std::fs::write(
            &bootstrap,
            serde_json::json!({ "vm_id": executor_id, "tenant_id": LOCAL_TENANT }).to_string(),
        )
        .expect("write the persisted bootstrap identity");
        let first_serial = enrolled["serial_hex"].as_str().expect("serial").to_string();

        // The daemon.
        let dials = Arc::new(AtomicU32::new(0));
        let blocked = Arc::new(AtomicBool::new(blocked));
        let connector = Arc::new(IdentityDirConnector {
            identity_dir: identity_dir.clone(),
            ca: ca.cert.der().clone(),
            gateway: gateway.addr,
            dials: dials.clone(),
            blocked: blocked.clone(),
        });
        let pool = ah_cli::server::enrollment_pool::EnrollmentPool::new(
            ah_cli::server::enrollment_pool::PoolConfig::new(connector),
        );
        let mut entry = ah_enroll_config::EnrollmentEntry::new("local", &base);
        entry.identity_provider = ah_enroll_config::IdentityProviderKind::Spiffe;
        entry.bootstrap_source = Some(bootstrap.clone());
        let mut registry = ah_enroll_config::EnrollmentRegistry::default();
        registry.upsert(entry);
        pool.start(&registry).await;

        LocalDaemon {
            gateway,
            database,
            rest_task,
            executor_id,
            identity_dir,
            first_serial,
            pool,
            dials,
            blocked,
            _dirs: (db_dir, state_dir),
        }
    }
}

/// A personal or BYO executor stays connected to a workstation hub (SQLite)
/// past its SVID's lifetime (Executor-Enrollment §3.1.1, "A service daemon
/// renews its SVID"; the owner decision of 2026-10-26 keeps such hosts
/// low-friction). Once the gateway re-checks a live connection's SVID, an
/// enrollment daemon that did not renew would be closed when its hour ran out.
///
/// The production enrollment pool runs one bootstrap-redeemed enrollment
/// against the production local gateway, and an in-process enrollment service
/// issues SVIDs living 12 seconds. Over more than three lifetimes the daemon
/// renews by itself, the gateway adopts each renewed serial, and the one
/// connection it dialled stays up: no reconnect, no closed handler.
#[test]
#[serial_test::serial(env)]
fn a_local_daemon_renews_its_svid_and_stays_connected_past_its_lifetime() {
    run_local_daemon_test(
        a_local_daemon_renews_its_svid_and_stays_connected_past_its_lifetime_body(),
    );
}

async fn a_local_daemon_renews_its_svid_and_stays_connected_past_its_lifetime_body() {
    const SVID_TTL_SECS: i64 = 12;
    const RUN_FOR: Duration = Duration::from_secs(40);
    let mut log = TestLog::new("local-daemon-renews");
    let LocalDaemon {
        gateway,
        database,
        rest_task,
        executor_id,
        identity_dir,
        first_serial,
        pool,
        dials,
        blocked: _,
        _dirs,
    } = LocalDaemon::start("k1-local-daemon", SVID_TTL_SECS).await;

    tokio::time::sleep(RUN_FOR).await;

    // The daemon keeps renewing while the test reads, and one renewal is not
    // one write: the hub records the issuance first, then the daemon writes
    // the new identity to disk and rebinds the gateway's lease. Renewals fall
    // two thirds into each 12 s lifetime, every 8 s, so RUN_FOR (40 s) lands
    // on one, and a single read taken inside it sees the new issuance with
    // the previous lease serial. Read until the three agree on the newest
    // serial: a renewal settles in milliseconds and the next is 8 s away, so
    // SETTLE is ample, and a lease or identity that never follows the newest
    // renewal still fails the assertions below with the last reading.
    const SETTLE: Duration = Duration::from_secs(3);
    let disk_serial = |pem: &str| {
        use x509_parser::prelude::FromDer as _;
        let der = rustls_pemfile::certs(&mut pem.as_bytes()).next()?.ok()?;
        let (_, cert) = x509_parser::certificate::X509Certificate::from_der(der.as_ref()).ok()?;
        Some(cert.raw_serial_as_string().to_ascii_lowercase().replace(':', ""))
    };
    let settle_by = tokio::time::Instant::now() + SETTLE;
    let mut readings = 0u32;
    let (issued, lease_serial, on_disk) = loop {
        readings += 1;
        let issued: Vec<(String, i64)> = sqlx::query(
            "SELECT serial_hex, expires_at FROM issued_svids WHERE vm_id = ? ORDER BY issued_at",
        )
        .bind(&executor_id)
        .fetch_all(database.pool())
        .await
        .expect("read the daemon's issuances")
        .iter()
        .map(|row| (row.get("serial_hex"), row.get("expires_at")))
        .collect();
        let lease_serial = ExecutorGatewayStore::new(database.pool())
            .get(DEFAULT_CELL_ID, &executor_id, LOCAL_TENANT)
            .await
            .expect("read the lease")
            .and_then(|lease| lease.svid_serial);
        let on_disk = std::fs::read_to_string(identity_dir.join("cert.pem")).expect("cert");
        let newest = issued.last().map(|(serial, _)| serial.clone());
        let settled = newest.is_some() && lease_serial == newest && disk_serial(&on_disk) == newest;
        if settled || tokio::time::Instant::now() >= settle_by {
            break (issued, lease_serial, on_disk);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.record(format!("readings until settled: {readings}"));
    let dialled = dials.load(Ordering::SeqCst);
    let finished = gateway.finished.load(Ordering::SeqCst);
    let outcomes = gateway.outcomes.lock().await.clone();
    let now = chrono::Utc::now().timestamp();
    log.record(format!(
        "first={first_serial} issued={issued:?} lease={lease_serial:?} dials={dialled} \
         finished={finished} outcomes={outcomes:?} now={now}"
    ));
    pool.shutdown().await;
    rest_task.abort();

    let latest = issued.last().map(|(serial, _)| serial.clone());
    assert!(
        issued.len() >= 4,
        "the daemon must have renewed at least three times in {RUN_FOR:?} of {SVID_TTL_SECS}s \
         SVIDs: {issued:?}"
    );
    assert!(
        issued
            .first()
            .is_some_and(|(serial, expires)| *serial == first_serial && *expires < now),
        "the identity the daemon connected with has expired: {issued:?}"
    );
    assert_eq!(
        dialled, 1,
        "the daemon must keep the one connection it dialled, never reconnect"
    );
    assert_eq!(
        finished, 0,
        "the gateway must not have closed the connection: {outcomes:?}"
    );
    assert_eq!(
        lease_serial, latest,
        "the gateway's lease follows the latest renewal"
    );
    assert!(
        latest.is_some_and(|serial| {
            use x509_parser::prelude::FromDer as _;
            let der = rustls_pemfile::certs(&mut on_disk.as_bytes())
                .next()
                .expect("a certificate")
                .expect("decode");
            let (_, cert) =
                x509_parser::certificate::X509Certificate::from_der(der.as_ref()).expect("parse");
            cert.raw_serial_as_string().to_ascii_lowercase().replace(':', "") == serial
        }),
        "the identity directory holds the latest renewal"
    );
    drop(gateway);
}

/// K2a (Executor-Enrollment §3.1.1, "The session-root label"): the production
/// enrollment pool reports in its `Hello` whether the account it runs agent
/// sessions as can become root, and the production gateway persists the label
/// with the rest of the executor's feature inventory, which is what the
/// executor listing reads. The label is this host's own probe's answer.
#[test]
#[serial_test::serial(env)]
fn a_daemons_hello_reports_whether_its_session_account_can_become_root() {
    run_local_daemon_test(
        a_daemons_hello_reports_whether_its_session_account_can_become_root_body(),
    );
}

async fn a_daemons_hello_reports_whether_its_session_account_can_become_root_body() {
    use ah_domain_types::executor_features::session_root::{FEATURE, SessionRootReport};

    let mut log = TestLog::new("hello-session-root");
    let daemon = LocalDaemon::start("k2a-session-root", 3_600).await;
    let inventory = ah_local_db::ExecutorFeaturesStore::new(daemon.database.pool());
    let advertised = timeout(STEP_TIMEOUT, async {
        loop {
            let features = inventory
                .list_for_executor_of_org(&daemon.executor_id, LOCAL_TENANT)
                .await
                .expect("read the executor's inventory");
            if features.iter().any(|feature| feature.name.as_str() == FEATURE) {
                return features;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let outcomes = daemon.gateway.outcomes.lock().await.clone();
    log.record(format!("advertised={advertised:?} outcomes={outcomes:?}"));
    let expected =
        tokio::task::spawn_blocking(ah_cli::server::session_root_probe::probe_session_root)
            .await
            .expect("probe this host");
    log.record(format!("expected={expected:?}"));
    daemon.pool.shutdown().await;
    daemon.rest_task.abort();

    let advertised = advertised.unwrap_or_else(|_| {
        panic!("the daemon's Hello must carry `{FEATURE}` within {STEP_TIMEOUT:?}: {outcomes:?}")
    });
    assert_eq!(
        SessionRootReport::from_features(&advertised),
        expected,
        "the persisted label is this host's probe's answer"
    );
}

/// Identity-Lifetimes.md §2 (operator decision 2026-11-10): a daemon that a
/// saturated hub kept away until its SVID had expired is not stranded. The
/// hub serves REST but refuses every QUIC dial from the daemon's start until
/// past its SVID's lifetime, so the renewal that rides the live connection
/// never runs and the certificate on disk expires, as nixos-ci-bare-001's
/// did. Once the hub takes dials again, the production enrollment pool renews
/// the expired, unrevoked SVID over REST before it reconnects, and the gateway
/// admits it as the same executor under the renewed serial.
///
/// A [`LocalDaemon`] test, so `serial(env)` through [`run_local_daemon_test`]:
/// run beside another, the other's restored environment took
/// `AH_DAEMON_DB_PATH` from under this one's reconnecting pool, which then
/// opened `%APPDATA%\agent-harbor\daemon.sqlite`.
#[test]
#[serial_test::serial(env)]
fn a_local_daemon_kept_away_past_its_svid_lifetime_renews_and_reconnects_as_itself() {
    run_local_daemon_test(
        a_local_daemon_kept_away_past_its_svid_lifetime_renews_and_reconnects_as_itself_body(),
    );
}

async fn a_local_daemon_kept_away_past_its_svid_lifetime_renews_and_reconnects_as_itself_body() {
    const SVID_LIFETIME_SECS: i64 = 3;
    /// Past the pool's reconnect backoff at the time the hub reopens.
    const RECONNECT_WITHIN: Duration = Duration::from_secs(90);
    let mut log = TestLog::new("local-daemon-kept-away");
    let daemon = LocalDaemon::start_with("kept-away", SVID_LIFETIME_SECS, true).await;

    // Kept away past the SVID's lifetime.
    let expired_at = daemon.first_not_after();
    while chrono::Utc::now().timestamp() <= expired_at + 1 {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let refused_dials = daemon.dials.load(Ordering::SeqCst);
    daemon.blocked.store(false, Ordering::SeqCst);
    log.record(format!(
        "hub reopened after {refused_dials} refused dials; the first SVID expired at {expired_at}"
    ));

    let lease_serial = timeout(RECONNECT_WITHIN, async {
        loop {
            let serial = ExecutorGatewayStore::new(daemon.database.pool())
                .get(DEFAULT_CELL_ID, &daemon.executor_id, LOCAL_TENANT)
                .await
                .ok()
                .flatten()
                .and_then(|lease| lease.svid_serial);
            if let Some(serial) = serial {
                return serial;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let issued: Vec<(String, String)> = sqlx::query(
        "SELECT serial_hex, vm_id FROM issued_svids WHERE vm_id = ? ORDER BY issued_at",
    )
    .bind(&daemon.executor_id)
    .fetch_all(daemon.database.pool())
    .await
    .expect("read the daemon's issuances")
    .iter()
    .map(|row| (row.get("serial_hex"), row.get("vm_id")))
    .collect();
    let outcomes = daemon.gateway.outcomes.lock().await.clone();
    log.record(format!(
        "first={} lease={lease_serial:?} issued={issued:?} dials={} outcomes={outcomes:?}",
        daemon.first_serial,
        daemon.dials.load(Ordering::SeqCst),
    ));
    daemon.pool.shutdown().await;
    daemon.rest_task.abort();

    assert!(
        refused_dials >= 1,
        "the hub refused the daemon's dials while away"
    );
    let lease_serial = lease_serial.unwrap_or_else(|_| {
        panic!(
            "the daemon never reconnected within {RECONNECT_WITHIN:?} after its SVID expired \
             ({})",
            log.path.display()
        )
    });
    assert_ne!(
        lease_serial, daemon.first_serial,
        "the daemon reconnects under a renewed serial, not the expired one"
    );
    assert!(
        issued.iter().any(|(serial, _)| *serial == lease_serial),
        "the serial it reconnected with is an issuance of the same executor: {issued:?}"
    );
}

impl LocalDaemon {
    /// `notAfter` of the SVID the daemon was enrolled with.
    fn first_not_after(&self) -> i64 {
        use x509_parser::prelude::FromDer as _;
        let pem = std::fs::read_to_string(self.identity_dir.join("cert.pem")).expect("cert");
        let der = rustls_pemfile::certs(&mut pem.as_bytes())
            .next()
            .expect("a certificate")
            .expect("decode the certificate");
        let (_, cert) =
            x509_parser::certificate::X509Certificate::from_der(der.as_ref()).expect("parse");
        cert.validity().not_after.timestamp()
    }
}

// ---------------------------------------------------------------------------
// Compute orders verified by enrollment (AQ8, FBAL-AREQ9)
// ---------------------------------------------------------------------------

/// Record in the issuance store, as the enrollment service does, that
/// `LOCAL_TENANT` issued `svid` to `vm_id` at `issued_at` (Unix seconds).
async fn record_svid(database: &Database, svid: &Svid, vm_id: &str, issued_at: i64) {
    ah_local_db::IssuedSvidStore::new(database.pool())
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: svid.serial_hex.clone(),
            tenant: LOCAL_TENANT.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: vm_id.to_string(),
            spiffe_id: executor_spiffe_id(vm_id),
            issued_at,
            expires_at: chrono::Utc::now().timestamp() + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's SVID");
}

/// A compute order for `machines` Linux x86_64 machines from an `example.test`
/// vendor, approved at `approved_at`, as the approval route leaves it: a
/// completed approval request carrying the order and an approving decision.
async fn approved_compute_order(
    database: &Database,
    tenant: &ah_local_db::TenantContext,
    machines: u32,
    approved_at: chrono::DateTime<chrono::Utc>,
) -> ah_local_db::LoginRequestId {
    approved_compute_order_expecting(
        database,
        tenant,
        machines,
        approved_at,
        ah_rest_api_contract::ExecutorExpectation {
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            ..Default::default()
        },
    )
    .await
}

/// [`approved_compute_order`] for machines that report what `expect` says.
async fn approved_compute_order_expecting(
    database: &Database,
    tenant: &ah_local_db::TenantContext,
    machines: u32,
    approved_at: chrono::DateTime<chrono::Utc>,
    expect: ah_rest_api_contract::ExecutorExpectation,
) -> ah_local_db::LoginRequestId {
    use ah_rest_api_contract::{
        AcquisitionKind, AcquisitionRecommendation, ApprovalDecisionRecord, ApprovalDocument,
        ApprovalOutcome, RecommendedLine, Vendor,
    };
    use ah_rest_server::compute_orders::{AcquisitionDocument, build_order, order_step};

    let document = AcquisitionDocument::parse(
        "compute-acquisition.md",
        "## Delivery details\n- Recipient: Example Receiving Desk\n",
    )
    .expect("parse the fixture document");
    let recommendation = AcquisitionRecommendation {
        review_id: "review-fixture".into(),
        kind: AcquisitionKind::Buy,
        vendor: Vendor {
            name: "Vendor One".into(),
            site: "shop.vendor-one.example.test".into(),
        },
        currency: "EUR".into(),
        lines: vec![RecommendedLine {
            description: "Server X".into(),
            quantity: machines,
            unit_price_minor: 100_000,
            price_source: "listing".into(),
            price_as_of: (approved_at - chrono::Duration::days(1)).format("%Y-%m-%d").to_string(),
            expect: Some(expect),
        }],
        contract: false,
        checkout_url: None,
        payment_method: None,
        confirmation_url: None,
    };
    let expires = (approved_at + chrono::Duration::days(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let order = build_order(
        &recommendation,
        &document,
        &expires,
        approved_at.date_naive(),
    )
    .expect("build the order");
    let approval = ApprovalDocument {
        category: "spend.approve".into(),
        step: order_step(&order),
        evidence: Vec::new(),
        requested_by: Some("acq-agent".into()),
        surface: None,
        decision: None,
        covered_by: None,
        pending_grant: None,
        pending_policy: None,
        also_requires: Vec::new(),
        also_covered_by: Vec::new(),
        order: Some(Box::new(order)),
        audit: Vec::new(),
    };
    let store = ah_local_db::LoginRequestStore::new(database, tenant);
    let raised = store
        .create_approval(&ah_local_db::CreateApprovalRequestParams {
            kind: ah_local_db::RequestKind::Approval,
            task_id: None,
            session_id: None,
            owner: Some("acq-agent".into()),
            approval: serde_json::to_value(&approval).expect("encode the approval document"),
            expires_at: Some(expires),
        })
        .await
        .expect("raise the order's approval request");
    let decision = ApprovalDecisionRecord {
        outcome: ApprovalOutcome::Approved,
        decided_by: "person-1".into(),
        decided_at: approved_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        approved_text: None,
        edited: false,
        reason: None,
        kind: Some(ah_rest_api_contract::DecisionKind::Person),
        subject: None,
        policy: None,
    };
    store
        .update_approval(raised.id, |_current, stored| {
            stored["decision"] = serde_json::to_value(&decision).expect("encode the decision");
            Ok(Some(ah_local_db::LoginStatus::Completed))
        })
        .await
        .expect("approve the order");
    raised.id
}

/// The executors matched to the order so far, and whether it is verified.
async fn order_matches(
    database: &Database,
    tenant: &ah_local_db::TenantContext,
    id: ah_local_db::LoginRequestId,
) -> (Vec<String>, bool) {
    let record = ah_local_db::LoginRequestStore::new(database, tenant)
        .get(id)
        .await
        .expect("read the order")
        .expect("the order exists");
    let document: ah_rest_api_contract::ApprovalDocument =
        serde_json::from_value(record.approval.expect("an approval document"))
            .expect("decode the approval document");
    let order = document.order.expect("the request carries the order");
    (
        order.verification.matches.iter().map(|m| m.executor_id.clone()).collect(),
        order.verification.is_verified(),
    )
}

/// Connect as `vm_id` presenting `svid`, reporting a Linux x86_64 machine,
/// disconnect, and wait until the gateway has handled `connections` in all.
async fn connect_and_leave(
    ca: &TestCa,
    gateway: &Gateway,
    svid: &Svid,
    vm_id: &str,
    connections: u32,
) {
    let mut hello =
        Hello::new(vm_id, AuthzContext::new(LOCAL_TENANT)).with_features(base_features());
    hello.labels.insert("os".into(), "linux".into());
    hello.labels.insert("arch".into(), "x86_64".into());
    let (executor, _) = Executor::connect_with_hello(ca, gateway.addr, svid, hello).await;
    executor.expect("the executor is admitted").close();
    gateway.wait_finished(connections).await;
}

/// AQ8 (FBAL-AREQ9) `compute_order_verified_through_the_gateway`: the real
/// gateway reports each executor it admits to the compute orders, with the
/// instant its organization first issued it an SVID from the issuance store.
/// A machine enrolled before the order was approved and one the store does not
/// know verify nothing, a matching machine that disconnects and reconnects
/// with a renewed SVID takes one place only (the gateway clears an executor's
/// feature inventory on disconnect, so that inventory cannot tell a
/// reconnection from an enrollment; the issuance store can), and the machines
/// enrolled after the approval verify the order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn compute_order_verified_through_the_gateway() {
    let mut log = TestLog::new("compute-order-enrollment");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(LOCAL_TENANT).expect("the local tenant id"),
    );
    let now = chrono::Utc::now();
    let order =
        approved_compute_order(&database, &tenant, 2, now - chrono::Duration::minutes(1)).await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;

    // Enrolled a day before the approval: not bought by the order.
    let old = issue_leaf(&ca, &executor_spiffe_id("exec-old"), &[], true);
    record_svid(&database, &old, "exec-old", now.timestamp() - 86_400).await;
    connect_and_leave(&ca, &gateway, &old, "exec-old", 1).await;
    // Admitted under the local tenant without an issuance row: unknown.
    let unknown = issue_leaf(&ca, &executor_spiffe_id("exec-unknown"), &[], true);
    connect_and_leave(&ca, &gateway, &unknown, "exec-unknown", 2).await;
    let after_old = order_matches(&database, &tenant, order).await;

    // Enrolled after the approval: the first machine.
    let first = issue_leaf(&ca, &executor_spiffe_id("exec-new-1"), &[], true);
    record_svid(&database, &first, "exec-new-1", now.timestamp()).await;
    connect_and_leave(&ca, &gateway, &first, "exec-new-1", 3).await;
    let after_first = order_matches(&database, &tenant, order).await;

    // The same machine reconnects with a renewed SVID: still one place.
    let renewed = issue_leaf(&ca, &executor_spiffe_id("exec-new-1"), &[], true);
    record_svid(&database, &renewed, "exec-new-1", now.timestamp() + 5).await;
    connect_and_leave(&ca, &gateway, &renewed, "exec-new-1", 4).await;
    let after_reconnect = order_matches(&database, &tenant, order).await;

    // A second new machine verifies the order.
    let second = issue_leaf(&ca, &executor_spiffe_id("exec-new-2"), &[], true);
    record_svid(&database, &second, "exec-new-2", now.timestamp()).await;
    connect_and_leave(&ca, &gateway, &second, "exec-new-2", 5).await;
    let after_second = order_matches(&database, &tenant, order).await;

    let outcomes = gateway.outcomes.lock().await.clone();
    log.record(format!(
        "outcomes={outcomes:?}\nafter_old={after_old:?}\nafter_first={after_first:?}\nafter_reconnect={after_reconnect:?}\nafter_second={after_second:?}"
    ));
    assert_eq!(
        after_old,
        (vec![], false),
        "an old or unknown machine verifies nothing"
    );
    assert_eq!(after_first, (vec!["exec-new-1".to_string()], false));
    assert_eq!(
        after_reconnect,
        (vec!["exec-new-1".to_string()], false),
        "a reconnecting machine counts once"
    );
    assert_eq!(
        after_second,
        (
            vec!["exec-new-1".to_string(), "exec-new-2".to_string()],
            true
        )
    );
}

/// The `os` feature this host's own probe reports, and the logical cores and
/// memory (MiB) it carries.
async fn probed_os_feature() -> (FeatureDescriptor, u64, u64) {
    let feature = ah_executor_features::Probe::run(&ah_executor_features::probes::os::OsProbe)
        .await
        .expect("the os probe runs")
        .expect("the os probe reports this host");
    let cores = feature.attributes.get("cpu_cores").and_then(|v| v.as_u64());
    let memory = feature.attributes.get("memory_mib").and_then(|v| v.as_u64());
    let (Some(cores), Some(memory)) = (cores, memory) else {
        panic!(
            "the os probe reports no host size: {:?}",
            feature.attributes
        );
    };
    (feature, cores, memory)
}

/// AQ8 (FBAL-AREQ9): an executor whose `Hello` carries this host's own `os` probe feature, as
/// the enrollment pool and `ah agent enroll` send it, reaches the gateway's
/// inventory with its logical cores and memory, and verifies an order whose
/// line expects this host's operating system, architecture, cores and the
/// memory it is sold with (its reported memory rounded up to the next GiB).
/// An order for a machine with more cores, approved before it and so visited
/// first, takes no place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn an_executor_reports_its_size_and_verifies_a_cpu_and_memory_line() {
    let mut log = TestLog::new("compute-order-host-size");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(LOCAL_TENANT).expect("the local tenant id"),
    );
    let (os_feature, cores, memory_mib) = probed_os_feature().await;
    let line = |min_cores: u64| ah_rest_api_contract::ExecutorExpectation {
        os: Some(std::env::consts::OS.into()),
        arch: Some(std::env::consts::ARCH.into()),
        min_cpu_cores: Some(u32::try_from(min_cores).expect("cores fit")),
        min_memory_gib: Some(u32::try_from(memory_mib.div_ceil(1024)).expect("memory fits")),
    };
    let now = chrono::Utc::now();
    let bigger = approved_compute_order_expecting(
        &database,
        &tenant,
        1,
        now - chrono::Duration::minutes(2),
        line(cores * 2),
    )
    .await;
    let fitting = approved_compute_order_expecting(
        &database,
        &tenant,
        1,
        now - chrono::Duration::minutes(1),
        line(cores),
    )
    .await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;

    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-sized"), &[], true);
    record_svid(&database, &svid, "exec-sized", now.timestamp()).await;
    // No labels or resources: the size travels in the probe's feature alone.
    let hello = Hello::new("exec-sized", AuthzContext::new(LOCAL_TENANT))
        .with_features(vec![os_feature.clone()]);
    let (executor, _) = Executor::connect_with_hello(&ca, gateway.addr, &svid, hello).await;
    let executor = executor.expect("the executor is admitted");
    let stored = ExecutorFeaturesStore::new(database.pool())
        .list_for_executor_of_org("exec-sized", LOCAL_TENANT)
        .await
        .expect("read the gateway's inventory");
    let stored_os = stored.iter().find(|feature| feature.name == os_feature.name).cloned();
    executor.close();
    gateway.wait_finished(1).await;
    let after_bigger = order_matches(&database, &tenant, bigger).await;
    let after_fitting = order_matches(&database, &tenant, fitting).await;

    log.record(format!(
        "probed cores={cores} memory_mib={memory_mib}\nstored={stored_os:?}\nbigger={after_bigger:?}\nfitting={after_fitting:?}"
    ));
    let stored_os = stored_os.expect("the gateway's inventory holds the os feature");
    assert_eq!(
        (
            stored_os.attributes.get("cpu_cores").and_then(|v| v.as_u64()),
            stored_os.attributes.get("memory_mib").and_then(|v| v.as_u64()),
        ),
        (Some(cores), Some(memory_mib)),
        "the reported size reaches the gateway's inventory"
    );
    assert_eq!(
        after_bigger,
        (vec![], false),
        "a machine with fewer cores than the line takes no place"
    );
    assert_eq!(
        after_fitting,
        (vec!["exec-sized".to_string()], true),
        "a machine of the line's size verifies the order"
    );
}

// ---------------------------------------------------------------------------
// Hosted: compute orders verified through the gateway's definers
// ---------------------------------------------------------------------------

/// The request login's [`Database`], signing each tenant transaction for the
/// organization it serves, as the hosted REST server's approval routes do.
#[derive(Debug)]
struct SignedOrgContext(ah_platform_api::security::OrgContextSigner);

#[async_trait::async_trait]
impl ah_local_db::connection::TenantTransactionContext for SignedOrgContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.0, org_id).await
    }
}

/// AQ8 (FBAL-AREQ9): a gateway on the restricted executor-gateway login of a converged hosted
/// catalog verifies org A's approved order when org A's executor (enrolled
/// after the approval) connects, through its SECURITY DEFINER functions, and
/// touches nothing of org B's: org B's matching approved order stays
/// unmatched, naming org B's request under org A records nothing, org A's
/// listing holds no org B request, and the gateway login itself can neither
/// read nor update a login request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn hosted_gateway_verifies_its_own_organizations_compute_order_only() {
    let mut log = TestLog::new("hosted-compute-order");
    let ca = generate_test_ca();
    let cell = HostedCell::prepare(&ca, "order").await;
    let instance = cell.instance_id.clone();
    let signed = Database::connect_existing_postgres(&cell.request_url, &PoolConfig::default())
        .await
        .expect("connect as the request login")
        .with_tenant_transaction_context(Arc::new(SignedOrgContext(
            test_support::org_context_signer_for_names(&cell.names),
        )));
    let tenant = |org: &str| {
        ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org).expect("an org id"))
    };
    let (tenant_a, tenant_b) = (tenant(&cell.org_a), tenant(&cell.org_b));
    // Approved before either organization issued the instance its SVID
    // (`now - 1`), so each order would take that organization's machine.
    let approved = chrono::Utc::now() - chrono::Duration::minutes(5);
    let order_a = approved_compute_order(&signed, &tenant_a, 1, approved).await;
    let order_b = approved_compute_order(&signed, &tenant_b, 1, approved).await;
    let gateway = Gateway::start(&ca, cell.gateway.clone(), "unused-on-postgres").await;

    let mut hello = Hello::new(&cell.instance_id, AuthzContext::new(&cell.org_a))
        .with_features(base_features());
    hello.labels.insert("os".into(), "linux".into());
    hello.labels.insert("arch".into(), "x86_64".into());
    let (executor, _) = Executor::connect_with_hello(&ca, gateway.addr, &cell.svid_a, hello).await;
    executor.expect("org A's executor is admitted").close();
    gateway.wait_finished(1).await;
    let after_a = order_matches(&signed, &tenant_a, order_a).await;
    let b_after_a = order_matches(&signed, &tenant_b, order_b).await;

    // What the gateway login can do on its own.
    let pool = cell.gateway.pool();
    let direct_read = sqlx::query("SELECT id FROM login_requests").fetch_all(pool).await;
    let direct_update =
        sqlx::query("UPDATE login_requests SET approval = approval").execute(pool).await;
    let holds_any: bool = sqlx::query_scalar(
        "SELECT has_table_privilege('login_requests', 'SELECT') \
             OR has_table_privilege('login_requests', 'UPDATE') \
             OR has_any_column_privilege('login_requests', 'SELECT, UPDATE')",
    )
    .fetch_one(pool)
    .await
    .expect("inspect the gateway login's privileges on login_requests");
    let listed_a: Vec<i64> = ah_local_db::hosted_compute_orders_for_enrollment(pool, &cell.org_a)
        .await
        .expect("list org A's approved orders")
        .into_iter()
        .map(|order| order.request_id)
        .collect();
    let cross = ah_local_db::hosted_record_compute_order_enrollment(
        pool,
        &cell.org_a,
        "exec-elsewhere",
        order_b.0,
        0,
        "2026-01-01T00:00:00.000Z",
    )
    .await
    .expect("the recorder answers");
    let b_after_cross = order_matches(&signed, &tenant_b, order_b).await;

    log.record(format!(
        "after_a={after_a:?}\nb_after_a={b_after_a:?}\nholds_any={holds_any}\ndirect_read={:?}\ndirect_update={:?}\nlisted_a={listed_a:?} (a={} b={})\ncross={cross:?}\nb_after_cross={b_after_cross:?}",
        direct_read.as_ref().map(Vec::len).map_err(ToString::to_string),
        direct_update.as_ref().map(|done| done.rows_affected()).map_err(ToString::to_string),
        order_a.0,
        order_b.0,
    ));
    signed.pool().close().await;
    cell.release().await;

    assert_eq!(
        after_a,
        (vec![instance], true),
        "org A's machine verifies org A's order on a hosted gateway"
    );
    assert_eq!(b_after_a, (vec![], false), "org B's order is untouched");
    assert!(
        !holds_any,
        "the gateway login holds no privilege on login_requests"
    );
    for (what, outcome) in [
        ("read", direct_read.map(|_| ()).map_err(|e| e.to_string())),
        (
            "update",
            direct_update.map(|_| ()).map_err(|e| e.to_string()),
        ),
    ] {
        assert!(
            outcome.as_ref().is_err_and(|error| error.contains("permission denied")),
            "the gateway login's own {what} of login_requests is denied: {outcome:?}"
        );
    }
    assert_eq!(
        listed_a,
        vec![order_a.0],
        "org A's listing holds org A's order only"
    );
    assert_eq!(
        cross, None,
        "org B's request named under org A records nothing"
    );
    assert_eq!(
        b_after_cross,
        (vec![], false),
        "org B's order is still untouched"
    );
}

/// AQ8 (FBAL-AREQ9): one executor is one machine even when two connections of
/// it are recorded at once on two different orders of its organization. The
/// recorder's row lock covers only the order it writes, so the "no order
/// holds the executor yet" check is serialized per organization by an
/// advisory lock. Deterministically: the first recording is held open in a
/// transaction of the gateway login, the second (on the other order) must
/// wait for it and then record nothing; without the organization lock it
/// records at once and the machine counts on both orders.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn hosted_recorder_counts_one_executor_once_across_concurrent_orders() {
    let mut log = TestLog::new("hosted-compute-order-concurrent");
    let ca = generate_test_ca();
    let cell = HostedCell::prepare(&ca, "orderrace").await;
    let signed = Database::connect_existing_postgres(&cell.request_url, &PoolConfig::default())
        .await
        .expect("connect as the request login")
        .with_tenant_transaction_context(Arc::new(SignedOrgContext(
            test_support::org_context_signer_for_names(&cell.names),
        )));
    let tenant_a = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(&cell.org_a).expect("an org id"),
    );
    let approved = chrono::Utc::now() - chrono::Duration::minutes(5);
    let first = approved_compute_order(&signed, &tenant_a, 1, approved).await;
    let second = approved_compute_order(&signed, &tenant_a, 1, approved).await;
    let record_sql = format!(
        "SELECT recorded, verified FROM {}($1, $2, $3, 0, '2026-01-01T00:00:00.000Z')",
        ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION
    );

    // The first recording, on its own gateway connection, left uncommitted.
    let pool = cell.gateway.pool().clone();
    let mut held = pool.begin().await.expect("begin the first recording");
    let (first_recorded, _): (bool, bool) = sqlx::query_as(&record_sql)
        .bind(&cell.org_a)
        .bind("exec-twice")
        .bind(first.0)
        .fetch_one(&mut *held)
        .await
        .expect("the first recording answers");
    // The second, concurrently, on another connection and the other order.
    let concurrent = tokio::spawn({
        let (pool, org, sql) = (pool.clone(), cell.org_a.clone(), record_sql.clone());
        async move {
            sqlx::query_as::<_, (bool, bool)>(&sql)
                .bind(org)
                .bind("exec-twice")
                .bind(second.0)
                .fetch_one(&pool)
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    let waited = !concurrent.is_finished();
    held.commit().await.expect("commit the first recording");
    let (second_recorded, _) = tokio::time::timeout(std::time::Duration::from_secs(30), concurrent)
        .await
        .expect("the second recording finishes once the first commits")
        .expect("the second recording's task")
        .expect("the second recording answers");
    let after_first = order_matches(&signed, &tenant_a, first).await;
    let after_second = order_matches(&signed, &tenant_a, second).await;

    log.record(format!(
        "first_recorded={first_recorded} waited={waited} second_recorded={second_recorded}\nafter_first={after_first:?}\nafter_second={after_second:?}"
    ));
    signed.pool().close().await;
    cell.release().await;

    assert!(first_recorded, "the first recording takes the machine");
    assert!(
        waited,
        "the second recording waits for the first organization-wide"
    );
    assert!(
        !second_recorded,
        "the same executor is not recorded on a second order"
    );
    assert_eq!(after_first, (vec!["exec-twice".to_string()], true));
    assert_eq!(after_second, (vec![], false));
}

/// What the gateway holds for `executor_id` of the local fleet tenant: its
/// lease (owned?, epoch), its registry bindings, its presence, its stored
/// inventory and whether `session`'s route still names an executor.
async fn local_holdings(
    gateway: &Gateway,
    database: &Database,
    executor_id: &str,
    session: &str,
) -> String {
    let lease = ExecutorGatewayStore::new(database.pool())
        .get(DEFAULT_CELL_ID, executor_id, LOCAL_TENANT)
        .await
        .expect("read the local lease")
        .map(|lease| (lease.owner_node.is_some(), lease.epoch));
    let presence = gateway
        .presence
        .snapshot_in(executor_id, &PresenceScope::org(LOCAL_TENANT.to_string()))
        .await
        .map(|record| record.state.presence);
    let routed = matches!(
        gateway.router.route_session(session).await,
        Some(ExecutorRoute::Executor { .. })
    );
    format!(
        "lease={lease:?} bindings={} presence={presence:?} inventory={:?} routed={routed}",
        gateway.registry.list_bindings().await.len(),
        inventory(database.pool(), executor_id, LOCAL_TENANT).await,
    )
}

/// A daemon handed over to a successor (`specs/Auto-Daemonization.md`
/// § Automatic fleet enrollment, step 4, amended 2026-12-08): the
/// predecessor leaves its enrollment connection open and the successor
/// connects as the same executor before the predecessor's connection goes
/// away. When the older connection then closes, the gateway leaves
/// everything the newer one holds: its lease (the newer claim's epoch fences
/// the older release), its registry binding and presence, its stored
/// feature inventory and the routes of its sessions. Without that fence the
/// older connection's close took the executor out of placement, wiped its
/// inventory and dropped its sessions' routes while the successor served
/// (`issues/2026-12-08-a-hand-over-drain-announces-goodbye-so-the-hub-drops-the-executor-even-when-a-successor-takes-over.org`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn an_older_connection_closing_after_a_newer_one_claimed_leaves_the_newer_ones_holdings() {
    let mut log = TestLog::new("older-closes-after-newer-claimed");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-handover"), &[], true);
    let (older, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-handover",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let older = older.expect("the predecessor's connection is admitted");
    let (newer, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-handover",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let newer = newer.expect("the successor's connection is admitted");
    let client: Arc<dyn ExecutorPullClient> = Arc::new(InertPullClient);
    gateway
        .router
        .set_executor_route_with_tenant(
            "sess-handover",
            "exec-handover".to_string(),
            LOCAL_TENANT.to_string(),
            client,
        )
        .await;
    let before = local_holdings(&gateway, &database, "exec-handover", "sess-handover").await;

    older.close();
    gateway.wait_finished(1).await;
    let after = local_holdings(&gateway, &database, "exec-handover", "sess-handover").await;
    log.record(format!("before={before}\nafter the older close={after}"));
    newer.close();
    gateway.wait_finished(2).await;

    assert_eq!(
        before,
        "lease=Some((true, 2)) bindings=1 presence=Some(Available) \
         inventory=[\"os.linux=available\", \"vm.kvm=available\"] routed=true",
        "the newer connection's claim holds the lease at epoch 2"
    );
    assert_eq!(
        after, before,
        "the older connection's close must leave the newer connection's holdings"
    );
}

/// The other order: the predecessor's connection goes away before the
/// successor connects (a crash, or a successor slower than the server's
/// idle timeout). The gateway releases the executor on that close, as for
/// any daemon that went away, and the successor's connection claims it
/// afresh with a newer epoch and holds everything again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn an_older_connection_closing_before_a_newer_one_connects_is_released_and_reclaimed() {
    let mut log = TestLog::new("older-closes-before-newer-connects");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let gateway = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    let svid = issue_leaf(&ca, &executor_spiffe_id("exec-handover"), &[], true);
    let (older, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-handover",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let older = older.expect("the predecessor's connection is admitted");
    older.close();
    gateway.wait_finished(1).await;
    let gone = local_holdings(&gateway, &database, "exec-handover", "sess-handover").await;

    let (newer, _) = Executor::connect(
        &ca,
        gateway.addr,
        "exec-handover",
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let newer = newer.expect("the successor's connection is admitted");
    let client: Arc<dyn ExecutorPullClient> = Arc::new(InertPullClient);
    gateway
        .router
        .set_executor_route_with_tenant(
            "sess-handover",
            "exec-handover".to_string(),
            LOCAL_TENANT.to_string(),
            client,
        )
        .await;
    let reclaimed = local_holdings(&gateway, &database, "exec-handover", "sess-handover").await;
    log.record(format!(
        "after the older close={gone}\nafter the newer connect={reclaimed}"
    ));
    newer.close();
    gateway.wait_finished(2).await;

    assert_eq!(
        gone, "lease=Some((false, 1)) bindings=0 presence=None inventory=[] routed=false",
        "a close with no newer connection releases the executor"
    );
    assert_eq!(
        reclaimed,
        "lease=Some((true, 2)) bindings=1 presence=Some(Available) \
         inventory=[\"os.linux=available\", \"vm.kvm=available\"] routed=true",
        "the newer connection claims the executor afresh"
    );
}

// ---------------------------------------------------------------------------
// The chat-history import token (HSS6)
// ---------------------------------------------------------------------------

/// Ask for a chat-history import token over `connection`.
async fn ask_chat_history_import_token(connection: &quinn::Connection) -> Option<ControlMessage> {
    ask(
        connection,
        &ControlMessage::IssueChatHistoryImportToken(
            ah_connectivity::control_messages::IssueChatHistoryImportToken {},
        ),
    )
    .await
}

/// The claims of an issued token, validated by the hub's own signer, or a
/// description of the answer that issued none.
fn issued_claims(
    answer: &Option<ControlMessage>,
    signer: &ah_rest_server::recording_upload_auth::RecordingUploadTokens,
) -> Result<
    (
        ah_rest_server::recording_upload_auth::RecordingUploadClaims,
        u64,
    ),
    String,
> {
    match answer {
        Some(ControlMessage::RecordingUploadTokenIssued(issued)) => signer
            .validate(&issued.token)
            .map(|claims| (claims, issued.expires_in_secs))
            .map_err(|error| format!("an issued token that does not validate: {error}")),
        other => Err(format!("no token: {other:?}")),
    }
}

/// Check that `claims` are a `chat_history_import` token for `executor_id`
/// of `org_id`, naming no session, for at most an hour.
fn assert_chat_history_import_claims(
    claims: &ah_rest_server::recording_upload_auth::RecordingUploadClaims,
    expires_in_secs: u64,
    executor_id: &str,
    org_id: &str,
) {
    use ah_rest_server::recording_upload_auth::RecordingUploadScope;
    assert_eq!(
        claims.scope_kind(),
        Some(RecordingUploadScope::ChatHistoryImport),
        "{claims:?}"
    );
    assert_eq!(
        claims.executor_id, executor_id,
        "the SVID's executor: {claims:?}"
    );
    assert_eq!(claims.org_id, org_id, "the SVID's organization: {claims:?}");
    assert!(
        claims.sid.is_empty(),
        "the token names no session: {claims:?}"
    );
    assert!(
        expires_in_secs > 0 && expires_in_secs <= 3_600,
        "a recording-upload token's lifetime, at most an hour: {expires_in_secs}"
    );
}

/// HSS6 (`specs/Hub-Synced-Session-Search.md` § "How a device obtains the
/// import token"): a workstation hub's gateway (SQLite, single-user) answers
/// `IssueChatHistoryImportToken` with a `chat_history_import` token carrying
/// the executor id and organization of the connection's SVID, signed by the
/// hub's signer; a gateway without a signing key refuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn a_workstation_gateway_issues_a_chat_history_import_token() {
    let mut log = TestLog::new("chat-history-import-token-local");
    let ca = generate_test_ca();
    let (database, _dir) = local_database().await;
    let signer = ah_rest_server::recording_upload_auth::RecordingUploadTokens::ephemeral();
    let gateway = Gateway::start_with_recording_tokens(
        &ca,
        database.clone(),
        LOCAL_TENANT,
        Some(signer.clone()),
    )
    .await;
    let executor_id = "exec-chat-import";
    let svid = issue_leaf(&ca, &executor_spiffe_id(executor_id), &[], true);
    record_svid(
        &database,
        &svid,
        executor_id,
        chrono::Utc::now().timestamp() - 1,
    )
    .await;
    let (executor, connection) = Executor::connect(
        &ca,
        gateway.addr,
        executor_id,
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the executor is admitted");
    let answer = ask_chat_history_import_token(&connection).await;
    log.record(format!("answer: {answer:?}"));
    executor.close();
    gateway.wait_finished(1).await;
    let (claims, expires_in_secs) = issued_claims(&answer, &signer).expect("a token");
    assert_chat_history_import_claims(&claims, expires_in_secs, executor_id, LOCAL_TENANT);

    // Without a signing key nothing can be issued.
    let (database, _dir) = local_database().await;
    let keyless = Gateway::start(&ca, database.clone(), LOCAL_TENANT).await;
    record_svid(
        &database,
        &svid,
        executor_id,
        chrono::Utc::now().timestamp() - 1,
    )
    .await;
    let (executor, connection) = Executor::connect(
        &ca,
        keyless.addr,
        executor_id,
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the executor is admitted");
    let answer = ask_chat_history_import_token(&connection).await;
    log.record(format!("keyless answer: {answer:?}"));
    executor.close();
    keyless.wait_finished(1).await;
    assert!(
        matches!(answer, Some(ControlMessage::RecordingUploadTokenRefused(_))),
        "a gateway without a signing key refuses: {answer:?}"
    );
}

/// HSS6: a multi-tenant server does not serve the chat-history ingestion
/// route (`501`), so its gateway refuses the token; it is recognised as for
/// `session_import`, by its PostgreSQL store (the hosted gateway login).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn a_multi_tenant_gateway_refuses_a_chat_history_import_token() {
    let mut log = TestLog::new("chat-history-import-token-hosted");
    let ca = generate_test_ca();
    let cell = HostedCell::prepare(&ca, "chatimp").await;
    let gateway = Gateway::start_with_recording_tokens(
        &ca,
        cell.gateway.clone(),
        "unused-on-postgres",
        Some(ah_rest_server::recording_upload_auth::RecordingUploadTokens::ephemeral()),
    )
    .await;
    let (executor, connection) = Executor::connect(
        &ca,
        gateway.addr,
        &cell.instance_id,
        &cell.svid_a,
        &cell.org_a,
        base_features(),
    )
    .await;
    let executor = executor.expect("org A's executor is admitted");
    let answer = ask_chat_history_import_token(&connection).await;
    log.record(format!("answer: {answer:?}"));
    executor.close();
    gateway.wait_finished(1).await;
    drop(gateway);
    cell.release().await;
    assert!(
        matches!(answer, Some(ControlMessage::RecordingUploadTokenRefused(_))),
        "a multi-tenant gateway issues no chat-history import token: {answer:?}"
    );
}

/// HSS6: a single-owner PostgreSQL hub is a single-user hub that serves the
/// chat-history ingestion route, so its gateway, whose fleet state shares
/// the hub's single-owner database, issues the token although its store is
/// PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn a_single_owner_postgres_gateway_issues_a_chat_history_import_token() {
    let mut log = TestLog::new("chat-history-import-token-single-owner");
    let admin_url = postgres_url();
    let dbname = format!("gwchatimp_{}", uniq());
    let admin = any_pool(&admin_url).await;
    sqlx::raw_sql(&format!("CREATE DATABASE {dbname}"))
        .execute(&admin)
        .await
        .expect("create the hub's database");
    let database = Arc::new(
        Database::open_single_owner_postgres(
            &url_with_database(&admin_url, &dbname),
            &PoolConfig::default(),
        )
        .await
        .expect("open the hub's single-owner PostgreSQL database"),
    );
    let ca = generate_test_ca();
    let signer = ah_rest_server::recording_upload_auth::RecordingUploadTokens::ephemeral();
    let gateway = Gateway::start_with_recording_tokens(
        &ca,
        database.clone(),
        LOCAL_TENANT,
        Some(signer.clone()),
    )
    .await;
    let executor_id = "exec-chat-import-pg";
    let svid = issue_leaf(&ca, &executor_spiffe_id(executor_id), &[], true);
    record_svid(
        &database,
        &svid,
        executor_id,
        chrono::Utc::now().timestamp() - 1,
    )
    .await;
    let (executor, connection) = Executor::connect(
        &ca,
        gateway.addr,
        executor_id,
        &svid,
        LOCAL_TENANT,
        base_features(),
    )
    .await;
    let executor = executor.expect("the executor is admitted");
    let answer = ask_chat_history_import_token(&connection).await;
    log.record(format!("answer: {answer:?}"));
    executor.close();
    gateway.wait_finished(1).await;
    drop(gateway);
    database.pool().close().await;
    let _ = sqlx::raw_sql(&format!("DROP DATABASE IF EXISTS {dbname} WITH (FORCE)"))
        .execute(&admin)
        .await;
    admin.close().await;
    let (claims, expires_in_secs) = issued_claims(&answer, &signer).expect("a token");
    assert_chat_history_import_claims(&claims, expires_in_secs, executor_id, LOCAL_TENANT);
}
