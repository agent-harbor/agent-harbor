// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor identity on a live connection (Batch K1 of the executor
//! identity-key hardening; `specs/Executor-Enrollment.md` §3.1 "Identity
//! domains" and §6.7.1, `specs/Durable-Execution-State-and-HA.md` §4).
//!
//! Every test runs a served, real-hosted, BYO-gated server (forced-RLS
//! PostgreSQL migrated by `ah-migrate`, the restricted request / maintenance /
//! worker / gateway logins) and an in-process executor gateway: the production
//! access-point connection handler ([`handle_executor_connection`]) on the
//! restricted gateway login and the production command-dispatch pass
//! ([`command_dispatch_worker::drain_once_concurrent`]). The executors are mTLS
//! QUIC clients presenting SVIDs chained to the deployment's executor CA.
//!
//! What the tests prove:
//!
//! - a revoked SVID's live connection is closed, and nothing is delivered on
//!   it after the revocation: no command, no credential grant;
//! - a service executor renews its SVID over the existing rotation path and
//!   keeps its live connection past the old certificate's expiry;
//! - a per-session VM's identity (the bootstrap scope `/vm-sessions/launch`
//!   mints) never joins the organization's executor pool: another member's
//!   task is never placed on it, and the gateway delivers it nothing but its
//!   own session's work;
//! - a renewal and a revocation of one identity serialize, so no renewed
//!   serial outlives a revocation, and a renewal proof is spent by its
//!   statement, so a malleated copy of its signature renews nothing;
//! - the dedicated gateway issues recording-upload tokens for live placements
//!   on the asking executor through the session-placement predicate, and its
//!   login reads no placement row.

#![allow(clippy::too_many_lines)]

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_cli::agent::access_point::{
    ExecutorConnectionContext, ExecutorRegistry, gateway_node_id, handle_executor_connection,
};
use ah_cli::agent::command_dispatch_worker;
use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello, RedeemCredentials};
use ah_connectivity::install_default_crypto_provider;
use ah_executor_control_proto::FencedPullRpcRequest;
use ah_identity_provider::PeerPolicy;
use ah_local_db::{
    AnyPool, CommandState, CommandStore, DEFAULT_CELL_ID, Database, EnqueueCommand,
    ExecutorCredentialKey, ExecutorGatewayStore, GrantBinding, NewCredentialGrant, PoolConfig,
    ServerNodeStore, shard_id_for,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::enrollment::EnrollmentService;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::executor_routing::StaticExecutorRouter;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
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
/// Longer than the gateway's periodic identity re-check (its lease renewal
/// interval, five seconds) plus scheduling slack.
const PAST_ONE_RECHECK: Duration = Duration::from_secs(8);
const TRUST_DOMAIN: &str = "executors.agentharbor.test";
const JWT_SECRET: &str = "hosted-executor-identity-test-secret-long-enough-for-hmac";
const JWT_ISSUER: &str = "https://platform.agentharbor.test";
const JWT_AUDIENCE: &str = "agent-harbor-rest";
const WORKER_PASSWORD: &str = "ah_k1_worker_pw";
const GATEWAY_PASSWORD: &str = "ah_k1_gateway_pw";
/// The deployment's executor credential key, shared by the served server and
/// the gateway (`AH_EXECUTOR_CREDENTIAL_KEY`).
const CREDENTIAL_KEY: [u8; 32] = [0x6e; 32];
/// The hub's session signing secret, from which the gateway derives the key it
/// signs recording-upload tokens with.
const RECORDING_SECRET: &str = "hosted-executor-identity-recording-secret";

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
            "hosted-executor-identity-{name}-{}.log",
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
    params.distinguished_name.push(DnType::CommonName, "AH K1 Identity Test CA");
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

/// An executor identity: its certificate, private key and serial.
#[derive(Clone)]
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

/// The SVID the served server's `POST /api/v1/executors/enroll` answered with.
fn svid_from_enroll_response(body: &Value) -> Svid {
    let cert_pem = body["cert_pem"].as_str().expect("cert_pem");
    let key_pem = body["key_pem"].as_str().expect("key_pem");
    let cert_der = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .next()
        .expect("a certificate")
        .expect("decode the certificate")
        .as_ref()
        .to_vec();
    let key_der = rustls_pemfile::private_key(&mut key_pem.as_bytes())
        .expect("decode the key")
        .expect("a private key")
        .secret_der()
        .to_vec();
    Svid {
        cert_der,
        key_der,
        serial_hex: body["serial_hex"].as_str().expect("serial_hex").to_string(),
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
// The executor side: a connection that records every request it is sent
// ---------------------------------------------------------------------------

/// One request the gateway delivered to an executor: the RPC verb, the session
/// it names (if any) and its command id (the fencing operation id).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Delivered {
    verb: String,
    session_id: Option<String>,
    command_id: String,
}

/// A connected executor. It records every request the gateway opens a stream
/// for. It never answers an agent run, so a delivered `ExecuteAgent` stays
/// `sent` (in flight) for as long as the test needs it to, and answers
/// anything else at once with `not_implemented`.
struct Link {
    connection: quinn::Connection,
    delivered: Arc<Mutex<Vec<Delivered>>>,
    _endpoint: Endpoint,
    _serving: tokio::task::JoinHandle<()>,
}

impl Link {
    async fn delivered(&self) -> Vec<Delivered> {
        self.delivered.lock().await.clone()
    }

    async fn wait_delivered(&self, command_id: &str) -> Delivered {
        timeout(STEP_TIMEOUT, async {
            loop {
                if let Some(found) =
                    self.delivered().await.into_iter().find(|d| d.command_id == command_id)
                {
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("command {command_id} was never delivered"))
    }

    /// Send one control message on a stream of its own and read the answer.
    async fn ask(&self, message: &ControlMessage) -> Result<Option<ControlMessage>, String> {
        let (mut send, mut recv) =
            self.connection.open_bi().await.map_err(|error| format!("open: {error}"))?;
        send.write_all(&serde_json::to_vec(message).expect("encode a control message"))
            .await
            .map_err(|error| format!("write: {error}"))?;
        send.finish().map_err(|error| format!("finish: {error}"))?;
        let bytes = timeout(STEP_TIMEOUT, recv.read_to_end(1024 * 1024))
            .await
            .map_err(|_| "no answer in time".to_string())?
            .map_err(|error| format!("read: {error}"))?;
        if bytes.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| format!("decode the answer: {error}"))
    }

    /// Whether the gateway closed this connection within `within`.
    async fn closed_within(&self, within: Duration) -> bool {
        timeout(within, self.connection.closed()).await.is_ok()
    }
}

// ---------------------------------------------------------------------------
// The hosted deployment
// ---------------------------------------------------------------------------

struct Member {
    user_id: String,
    bearer: String,
}

struct Org {
    org_id: String,
    team_id: String,
    owner: Member,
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

struct Response {
    status: StatusCode,
    body: Value,
    text: String,
}

/// A served real-hosted BYO deployment and its executor gateway.
struct Hosted {
    log: std::sync::Mutex<TestLog>,
    admin: AnyPool,
    names: PgNames,
    fixture: HostedFixture,
    gateway_db: Arc<Database>,
    ca: TestCa,
    gateway_addr: std::net::SocketAddr,
    /// The served server's enrollment service: what `/vm-sessions/launch`
    /// mints its per-VM bootstrap tokens with.
    enrollment: EnrollmentService,
    /// The delivery worker's login, which enqueues the raw commands.
    worker_url: String,
    /// What the gateway signs recording-upload tokens with.
    recording_tokens: ah_rest_server::recording_upload_auth::RecordingUploadTokens,
    base: String,
    client: reqwest::Client,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<Result<(), ah_rest_server::error::ServerError>>>,
    background: Vec<tokio::task::AbortHandle>,
    _server_dir: tempfile::TempDir,
    _ca_files: tempfile::TempDir,
}

impl Hosted {
    async fn new(name: &str) -> Self {
        let log = TestLog::new(name);
        let ca = generate_test_ca();
        let admin_url = postgres_url();
        let dbname = format!("k1id_{}", uniq());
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
        let recording_tokens =
            ah_rest_server::recording_upload_auth::RecordingUploadTokens::from_session_secret(
                RECORDING_SECRET,
            );
        let mut background = Vec::new();
        {
            let context = ExecutorConnectionContext {
                registry: ExecutorRegistry::new(),
                presence: Some(presence.clone()),
                expected_tenant_id: "unused-on-postgres".to_string(),
                database: Some(gateway_db.clone()),
                executor_router: Some(Arc::new(StaticExecutorRouter::new())),
                host_registry: None,
                credential_key: ExecutorCredentialKey::from_bytes(&CREDENTIAL_KEY),
                recording_upload_tokens: Some(recording_tokens.clone()),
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
                worker_database_url: Some(worker_url.clone()),
                maintenance_database_url: Some(maintenance_url),
                org_context_signer: Some(test_support::org_context_signer_for_tests()),
                sso_secrets_kek: Some((vec![0x11u8; 32], "k1-test-kek".to_string())),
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
                executor_credential_key: ExecutorCredentialKey::from_bytes(&CREDENTIAL_KEY),
                max_session_lifetime_secs: None,
                executor_svid_lifetime_secs: None,
            },
            hosted_pg_names: Some(names.clone()),
            ..Default::default()
        };
        let dependencies = Box::pin(DefaultServerDependencies::new(config.clone()))
            .await
            .expect("hosted dependencies");
        let (state, server_background) = dependencies.into_state_with_abort_handles();
        let enrollment =
            state.enrollment_service.clone().expect("the hosted server runs enrollment");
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
        background.extend(server_background);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client");
        Self {
            log: std::sync::Mutex::new(log),
            admin,
            names,
            fixture,
            gateway_db,
            ca,
            gateway_addr,
            enrollment,
            worker_url,
            recording_tokens,
            base,
            client,
            shutdown: Some(shutdown),
            server: Some(handle),
            background,
            _server_dir: server_dir,
            _ca_files: ca_files,
        }
    }

    fn record(&self, message: impl AsRef<str>) {
        self.log.lock().unwrap_or_else(|poison| poison.into_inner()).record(message);
    }

    async fn seed_user(&self, org_id: &str, team_id: &str, role: &str) -> Member {
        let email = format!("k1-{}@example.test", uniq());
        let user_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, 'K1 user', 1)",
        )
        .bind(&user_id)
        .bind(&email)
        .execute(&self.admin)
        .await
        .expect("seed a user");
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, $4)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(org_id)
        .bind(&user_id)
        .bind(role)
        .execute(&self.admin)
        .await
        .expect("make the user an organization member");
        sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
             VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
        )
        .bind(format!("membership-{}", uniq()))
        .bind(team_id)
        .bind(org_id)
        .bind(&user_id)
        .execute(&self.admin)
        .await
        .expect("make the user a team member");
        Member {
            bearer: bearer(&user_id, &email, org_id),
            user_id,
        }
    }

    async fn seed_org(&self) -> Org {
        let org_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, 'K1 Org', $2, 'active', 'team')",
        )
        .bind(&org_id)
        .bind(format!("k1-{}", uniq()))
        .execute(&self.admin)
        .await
        .expect("seed an organization");
        let team_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ($1, $2::uuid, 'K1 team', $3, 'active')",
        )
        .bind(&team_id)
        .bind(&org_id)
        .bind(format!("k1-team-{}", uniq()))
        .execute(&self.admin)
        .await
        .expect("seed a team");
        let owner = self.seed_user(&org_id, &team_id, "owner").await;
        Org {
            org_id,
            team_id,
            owner,
        }
    }

    /// An operator-enrolled pool executor of `org`: its SVID, signed by the
    /// deployment's executor CA and recorded as the enrollment service records
    /// one.
    async fn seed_pool_executor(&self, org: &Org, label: &str) -> (String, Svid) {
        let executor_id = format!("k1-{label}-executor-{}", uniq());
        let svid = issue_leaf(&self.ca, &executor_spiffe_id(&executor_id), &[], true);
        let now = chrono::Utc::now().timestamp();
        ah_local_db::IssuedSvidStore::new(&self.admin)
            .record_issued(&ah_local_db::IssuedSvidRow {
                serial_hex: svid.serial_hex.clone(),
                tenant: org.org_id.clone(),
                team_id: Some(org.team_id.clone()),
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
        (executor_id, svid)
    }

    /// Connect an executor presenting `svid` as `executor_id` of `org_id`, and
    /// wait until its lease is live.
    async fn connect(&self, executor_id: &str, org_id: &str, svid: &Svid) -> Link {
        let mut endpoint =
            Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
        endpoint.set_default_client_config(executor_client_config(&self.ca, svid));
        let connection = endpoint
            .connect(self.gateway_addr, "localhost")
            .expect("start the QUIC handshake")
            .await
            .expect("complete the mTLS handshake");
        let (mut send, mut recv) = connection.open_bi().await.expect("open the control stream");
        let hello = Hello::new(executor_id, AuthzContext::new(org_id.to_string()));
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
            other => panic!("executor {executor_id} was not admitted: {other:?}"),
        }
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let serving = {
            let connection = connection.clone();
            let delivered = delivered.clone();
            tokio::spawn(async move {
                let mut held = Vec::new();
                while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                    let Ok(fenced) = ah_executor_control_proto::read_message::<
                        _,
                        FencedPullRpcRequest,
                    >(&mut recv)
                    .await
                    else {
                        continue;
                    };
                    delivered.lock().await.push(Delivered {
                        verb: fenced.request.method_name().to_string(),
                        session_id: fenced.request.session_id().map(str::to_string),
                        command_id: fenced.fencing.operation_id.clone(),
                    });
                    if fenced.request.method_name() == "execute_agent" {
                        // An agent run is never answered: the command stays in
                        // flight, holding its credential grant redeemable.
                        held.push(send);
                    } else {
                        // Anything else is answered at once, so the gateway's
                        // in-turn delivery moves on to the next command.
                        let _ = ah_executor_control_proto::write_message(
                            &mut send,
                            &ah_executor_control_proto::PullRpcResponse::Error(
                                ah_executor_control_proto::PullRpcError::not_implemented(
                                    "k1 test executor",
                                ),
                            ),
                        )
                        .await;
                        let _ = send.finish();
                    }
                }
            })
        };
        self.wait_lease(executor_id, org_id, true).await;
        self.record(format!("executor {executor_id} of {org_id} connected"));
        Link {
            connection,
            delivered,
            _endpoint: endpoint,
            _serving: serving,
        }
    }

    /// Wait until `executor_id`'s lease for `org_id` is held (or released).
    /// Read from the lease row itself rather than through the placement
    /// queries, which a session-scoped identity never satisfies.
    async fn wait_lease(&self, executor_id: &str, org_id: &str, live: bool) {
        timeout(STEP_TIMEOUT, async {
            loop {
                let active = ExecutorGatewayStore::new(&self.admin)
                    .get(DEFAULT_CELL_ID, executor_id, org_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|lease| lease.owner_node.is_some() && lease.svid_serial.is_some());
                if active == live {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("executor {executor_id}'s lease never became live={live}"));
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Option<(&Member, &Org)>,
        body: Option<Value>,
    ) -> Response {
        let mut request = self
            .client
            .request(method.clone(), format!("{}{path}", self.base))
            .header("host", "agent-harbor.com");
        if let Some((member, org)) = auth {
            request = request
                .header(reqwest::header::AUTHORIZATION, &member.bearer)
                .header("X-AH-Tenant", &org.org_id)
                .header("X-AH-Team", &org.team_id);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = timeout(STEP_TIMEOUT, request.send())
            .await
            .unwrap_or_else(|_| panic!("{method} {path} did not answer in time"))
            .expect("send the hosted request");
        let status = response.status();
        let text = response.text().await.expect("read the hosted response");
        self.record(format!("{method} {path} -> {status} {text}"));
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Response { status, body, text }
    }

    async fn post(&self, path: &str, auth: Option<(&Member, &Org)>, body: Value) -> Response {
        self.send(reqwest::Method::POST, path, auth, Some(body)).await
    }

    /// Enqueue a command for `executor_id` through the delivery worker's
    /// login, as a dispatching replica does; `grant` installs a credential
    /// grant with it.
    async fn enqueue(
        &self,
        org_id: &str,
        executor_id: &str,
        session_id: &str,
        verb: &str,
        payload: Value,
        grant: Option<NewCredentialGrant<'_>>,
    ) -> String {
        let command_id = uuid::Uuid::new_v4().to_string();
        let command = EnqueueCommand {
            command_id: command_id.clone(),
            executor_id: executor_id.to_string(),
            cell_id: DEFAULT_CELL_ID.to_string(),
            shard_id: shard_id_for(org_id, "session", session_id),
            org_id: org_id.to_string(),
            shard_epoch: 1,
            verb: verb.to_string(),
            payload: Some(payload.to_string()),
            idempotent: false,
            priority: 0,
            expires_in_secs: Some(600),
        };
        let worker = any_pool(&self.worker_url).await;
        let store = CommandStore::new(&worker);
        match grant {
            Some(grant) => {
                store
                    .enqueue_with_credential_grant(&command, &grant)
                    .await
                    .expect("enqueue a credentialed command");
            }
            None => {
                store.enqueue(&command).await.expect("enqueue a command");
            }
        }
        worker.close().await;
        self.record(format!("enqueued {verb} {command_id} for {executor_id}"));
        command_id
    }

    /// `POST /api/v1/executors/enroll` with `method = "svid_renewal"` for
    /// `svid`, with a fresh proof of possession signed by its key
    /// ([`ah_executor_control_proto::svid_renewal::sign`]).
    async fn renew_with_proof(&self, org: &Org, svid: &Svid) -> Response {
        let body = renewal_body(org, svid, chrono::Utc::now().timestamp());
        self.post("/api/v1/executors/enroll", None, body).await
    }

    async fn command_state(&self, command_id: &str) -> Option<CommandState> {
        CommandStore::new(&self.admin)
            .state_of(command_id)
            .await
            .expect("command state")
    }

    async fn finish(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(server) = self.server.take() {
            let _ = timeout(STEP_TIMEOUT, server).await;
        }
        for handle in self.background.drain(..) {
            handle.abort();
        }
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

/// A sealed credential grant for one `ExecuteAgent` of `executor_id`, and the
/// reference its command carries.
fn credential_grant(
    org_id: &str,
    executor_id: &str,
    command_id: &str,
) -> ah_local_db::SealedCredentialGrant {
    let key = ExecutorCredentialKey::from_bytes(&CREDENTIAL_KEY).expect("credential key");
    let bundle = ah_executor_control_proto::CredentialBundle {
        credential_env: vec![ah_executor_control_proto::AgentCredentialEnv {
            name: "K1_SECRET".to_string(),
            value: "k1-secret-value".to_string(),
        }],
        credential_files: Vec::new(),
    };
    ah_local_db::seal_credential_grant(
        &key,
        &GrantBinding {
            org_id,
            executor_id,
            command_id,
        },
        &serde_json::to_vec(&bundle).expect("encode the bundle"),
    )
    .expect("seal the grant")
}

/// The PEM of a DER certificate.
fn cert_pem(der: &[u8]) -> String {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in body.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// The PEM of a DER PKCS#8 private key.
fn key_pem(der: &[u8]) -> String {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
    for line in body.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END PRIVATE KEY-----\n");
    pem
}

/// A renewal request for `svid` of `org`, signed at `signed_at`.
fn renewal_body(org: &Org, svid: &Svid, signed_at: i64) -> Value {
    use base64::Engine as _;
    let signature = ah_executor_control_proto::svid_renewal::sign(
        &svid.key_der,
        &svid.serial_hex,
        &org.org_id,
        signed_at,
    )
    .expect("sign the renewal");
    json!({
        "method": ah_executor_control_proto::svid_renewal::SVID_RENEWAL_METHOD,
        "proof": {
            "cert_pem": cert_pem(&svid.cert_der),
            "org_id": org.org_id,
            "signed_at": signed_at,
            "signature": base64::engine::general_purpose::STANDARD.encode(signature),
        },
    })
}

/// The other valid encoding of an ASN.1 DER ECDSA P-256 signature `(r, s)`:
/// `(r, n - s)`, which verifies for the same statement and key (SEC 1 v2
/// §4.1.4, <https://www.secg.org/sec1-v2.pdf>; `ring` does not require a
/// low `s`). A verifier that spends the signature bytes would take it for a
/// fresh proof.
fn malleated_signature(der: &[u8]) -> Vec<u8> {
    // The order n of the P-256 group (FIPS 186-4 D.1.2.3).
    const N: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63,
        0x25, 0x51,
    ];
    fn integer(bytes: &[u8]) -> (&[u8], &[u8]) {
        assert_eq!(bytes[0], 0x02, "an INTEGER");
        let len = usize::from(bytes[1]);
        (&bytes[2..2 + len], &bytes[2 + len..])
    }
    fn encode(value: &[u8]) -> Vec<u8> {
        let start = value.iter().position(|byte| *byte != 0).unwrap_or(value.len() - 1);
        let mut content = value[start..].to_vec();
        if content[0] & 0x80 != 0 {
            content.insert(0, 0);
        }
        let mut out = vec![0x02, u8::try_from(content.len()).expect("short")];
        out.extend(content);
        out
    }
    assert_eq!(der[0], 0x30, "a SEQUENCE");
    let (r, rest) = integer(&der[2..]);
    let (s, _) = integer(rest);
    let mut s32 = [0u8; 32];
    let s = &s[s.len().saturating_sub(32)..];
    s32[32 - s.len()..].copy_from_slice(s);
    // n - s, big-endian, with borrow.
    let mut flipped = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let mut digit = i16::from(N[i]) - i16::from(s32[i]) - borrow;
        borrow = 0;
        if digit < 0 {
            digit += 256;
            borrow = 1;
        }
        flipped[i] = u8::try_from(digit).expect("a byte");
    }
    assert_eq!(borrow, 0, "s < n");
    let body: Vec<u8> = [encode(r), encode(&flipped)].concat();
    let mut out = vec![0x30, u8::try_from(body.len()).expect("short")];
    out.extend(body);
    out
}

// ---------------------------------------------------------------------------
// Item 2: renewal keeps a service executor's live connection
// ---------------------------------------------------------------------------

/// A service executor renews the SVID it redeemed itself over the rotation
/// path (the production daemon renewal, `ah_cli::server::svid_renewal`) and
/// tells the gateway over its live connection, which adopts the renewed
/// serial: the connection outlives the old SVID's expiry and keeps getting
/// work. The renewal path refuses a replayed proof (byte for byte, or under
/// the other valid encoding of its ECDSA signature), a stale one, one signed
/// by another key and a certificate the deployment's CA did not sign.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_service_executor_renews_its_svid_and_keeps_its_connection() {
    let hosted = Hosted::new("renewal-keeps-connection").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "svc").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;

    // The daemon's identity directory, as its bootstrap redemption wrote it.
    let identity_dir = tempfile::tempdir().expect("identity dir");
    std::fs::write(
        identity_dir.path().join("cert.pem"),
        cert_pem(&svid.cert_der),
    )
    .expect("write the certificate");
    std::fs::write(identity_dir.path().join("key.pem"), key_pem(&svid.key_der))
        .expect("write the key");
    std::fs::write(identity_dir.path().join("ca.pem"), hosted.ca.cert.pem()).expect("write the CA");
    let identity = ah_cli::server::svid_renewal::RenewableIdentity::in_identity_dir(
        identity_dir.path(),
        hosted.base.clone(),
        org.org_id.clone(),
    );
    let renewed = identity.renew().await.expect("the daemon renews its SVID");
    ah_cli::server::svid_renewal::announce(&link.connection, &renewed.serial_hex)
        .await
        .expect("the gateway adopts the renewed SVID");
    let lease_serial = ExecutorGatewayStore::new(&hosted.admin)
        .get(DEFAULT_CELL_ID, &executor_id, &org.org_id)
        .await
        .expect("read the lease")
        .and_then(|lease| lease.svid_serial);
    let on_disk = std::fs::read_to_string(identity_dir.path().join("cert.pem")).expect("cert");

    // The old SVID expires.
    sqlx::query("UPDATE issued_svids SET expires_at = $1 WHERE serial_hex = $2")
        .bind(chrono::Utc::now().timestamp() - 1)
        .bind(&svid.serial_hex)
        .execute(&hosted.admin)
        .await
        .expect("expire the old SVID");
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    let session_id = format!("k1-after-renewal-{}", uniq());
    let after = if closed {
        None
    } else {
        let command = hosted
            .enqueue(
                &org.org_id,
                &executor_id,
                &session_id,
                "get_session_diff",
                json!({ "session_id": session_id }),
                None,
            )
            .await;
        Some(timeout(Duration::from_secs(20), link.wait_delivered(&command)).await.is_ok())
    };

    // The refusals.
    let renewed_svid = Svid {
        cert_der: rustls_pemfile::certs(&mut on_disk.as_bytes())
            .next()
            .expect("a certificate")
            .expect("decode")
            .as_ref()
            .to_vec(),
        key_der: rustls_pemfile::private_key(
            &mut std::fs::read_to_string(identity_dir.path().join("key.pem"))
                .expect("key")
                .as_bytes(),
        )
        .expect("decode the key")
        .expect("a key")
        .secret_der()
        .to_vec(),
        serial_hex: renewed.serial_hex.clone(),
    };
    let now = chrono::Utc::now().timestamp();
    let replayed_body = renewal_body(&org, &renewed_svid, now);
    // The same statement under the other valid encoding of its signature.
    let malleate = |body: &Value| {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        let signature = b64
            .decode(body["proof"]["signature"].as_str().expect("signature"))
            .expect("base64");
        let mut body = body.clone();
        body["proof"]["signature"] = json!(b64.encode(malleated_signature(&signature)));
        body
    };
    let malleated_body = malleate(&replayed_body);
    let first = hosted.post("/api/v1/executors/enroll", None, replayed_body.clone()).await;
    let replay = hosted.post("/api/v1/executors/enroll", None, replayed_body).await;
    let malleated_replay = hosted.post("/api/v1/executors/enroll", None, malleated_body).await;
    // A malleated signature does verify: over a statement never spent, it
    // renews, so the refusal above is the replay's.
    let malleated_fresh = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            malleate(&renewal_body(&org, &renewed_svid, now + 1)),
        )
        .await;
    let stale = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(&org, &renewed_svid, now - 3_600),
        )
        .await;
    let other_key = issue_leaf(&hosted.ca, &executor_spiffe_id(&executor_id), &[], true);
    let wrong_key = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(
                &org,
                &Svid {
                    key_der: other_key.key_der,
                    ..renewed_svid.clone()
                },
                now,
            ),
        )
        .await;
    // A certificate another CA signed, repeating the live serial.
    let foreign_ca = generate_test_ca();
    let forged = {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.subject_alt_names.push(SanType::URI(
            executor_spiffe_id(&executor_id).try_into().expect("SAN"),
        ));
        let serial: Vec<u8> = (0..renewed.serial_hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&renewed.serial_hex[i..i + 2], 16).expect("hex"))
            .collect();
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        let key = KeyPair::generate().expect("key");
        let cert = params.signed_by(&key, &foreign_ca.cert, &foreign_ca.key).expect("sign");
        Svid {
            cert_der: cert.der().to_vec(),
            key_der: key.serialize_der(),
            serial_hex: renewed.serial_hex.clone(),
        }
    };
    let foreign = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(&org, &forged, now),
        )
        .await;
    hosted.record(format!(
        "renewed={renewed:?} lease_serial={lease_serial:?} closed={closed} after={after:?}          first={} replay={} malleated_replay={} malleated_fresh={} stale={} wrong_key={} foreign={}",
        first.status,
        replay.status,
        malleated_replay.status,
        malleated_fresh.status,
        stale.status,
        wrong_key.status,
        foreign.status
    ));

    assert_ne!(
        renewed.serial_hex, svid.serial_hex,
        "a renewal issues a new serial"
    );
    assert_eq!(
        lease_serial.as_deref(),
        Some(renewed.serial_hex.as_str()),
        "the gateway rebinds its lease to the renewed SVID"
    );
    assert_eq!(
        rustls_pemfile::certs(&mut on_disk.as_bytes()).count(),
        1,
        "the identity directory holds the renewed certificate"
    );
    assert!(
        !closed,
        "the live connection must outlive the old SVID's expiry once it renewed"
    );
    assert_eq!(
        after,
        Some(true),
        "the renewed connection keeps getting work"
    );
    assert_eq!(
        first.status,
        StatusCode::OK,
        "a fresh proof renews: {}",
        first.text
    );
    assert_eq!(
        malleated_fresh.status,
        StatusCode::OK,
        "a malleated signature over a fresh statement verifies: {}",
        malleated_fresh.text
    );
    for (what, response) in [
        ("a replayed proof", &replay),
        (
            "a replayed proof under its malleated signature",
            &malleated_replay,
        ),
        ("a stale proof", &stale),
        ("a proof signed by another key", &wrong_key),
        ("a certificate another CA signed", &foreign),
    ] {
        assert_eq!(
            response.status,
            StatusCode::UNAUTHORIZED,
            "{what} must be refused: {}",
            response.text
        );
        assert_eq!(
            response.body["error"], "renewal_refused",
            "{what}: {}",
            response.text
        );
    }
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Item 2: a revoked SVID's live connection
// ---------------------------------------------------------------------------

/// Revoke `executor_id` as `org`'s owner (`POST /api/v1/executors/{id}/revoke`).
async fn revoke(hosted: &Hosted, org: &Org, executor_id: &str) {
    hosted.record(format!("revoking {executor_id} as {}", org.owner.user_id));
    let revoked = hosted
        .post(
            &format!("/api/v1/executors/{executor_id}/revoke"),
            Some((&org.owner, org)),
            json!({}),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK, "revoke: {}", revoked.text);
}

/// Enqueue a credentialed agent run for `executor_id`, wait until it is
/// delivered (it stays in flight: the test executor never answers an agent
/// run), and return its command id and the single-use reference it carries.
async fn deliver_credentialed_run(
    hosted: &Hosted,
    org: &Org,
    executor_id: &str,
    session_id: &str,
    link: &Link,
) -> (String, String) {
    let command_id = uuid::Uuid::new_v4().to_string();
    let sealed = credential_grant(&org.org_id, executor_id, &command_id);
    let command = EnqueueCommand {
        command_id: command_id.clone(),
        executor_id: executor_id.to_string(),
        cell_id: DEFAULT_CELL_ID.to_string(),
        shard_id: shard_id_for(&org.org_id, "session", session_id),
        org_id: org.org_id.clone(),
        shard_epoch: 1,
        verb: "execute_agent".to_string(),
        payload: Some(
            json!({
                "session_id": session_id,
                "agent": "codex",
                "credential_reference": sealed.reference,
            })
            .to_string(),
        ),
        idempotent: false,
        priority: 0,
        expires_in_secs: Some(600),
    };
    let worker = any_pool(&hosted.worker_url).await;
    CommandStore::new(&worker)
        .enqueue_with_credential_grant(
            &command,
            &NewCredentialGrant {
                secret_sha256: &sealed.secret_sha256,
                sealed_bundle: &sealed.sealed_bundle,
            },
        )
        .await
        .expect("enqueue the credentialed run");
    worker.close().await;
    link.wait_delivered(&command_id).await;
    (command_id, sealed.reference)
}

/// Once an organization owner revokes an executor
/// (`POST /api/v1/executors/{id}/revoke`), its live connection is released no
/// credential grant, not even that of a run delivered before the revocation,
/// and the gateway closes the connection when it is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_svids_live_connection_is_released_no_credentials() {
    let hosted = Hosted::new("revoked-no-credentials").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "a").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let session_id = format!("k1-session-{}", uniq());
    let (command_id, reference) =
        deliver_credentialed_run(&hosted, &org, &executor_id, &session_id, &link).await;

    revoke(&hosted, &org, &executor_id).await;
    let revoked_at = Instant::now();
    // At once, before any periodic check could run, the executor redeems the
    // in-flight run's credentials.
    let redemption = link
        .ask(&ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id,
            reference,
        }))
        .await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    hosted.record(format!(
        "redemption={redemption:?} closed={closed} (after {:?})",
        revoked_at.elapsed()
    ));
    assert!(
        !matches!(redemption, Ok(Some(ControlMessage::CredentialsRedeemed(_)))),
        "a revoked executor's live connection must not be released a credential grant: \
         {redemption:?}"
    );
    assert!(
        closed,
        "the gateway must close a revoked executor's live connection"
    );
    hosted.finish().await;
}

/// Once an organization owner revokes an executor, no command is delivered on
/// its live connection any more, even one enqueued at once, before the
/// gateway's periodic check, and the connection is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_svids_live_connection_is_delivered_no_command() {
    let hosted = Hosted::new("revoked-no-command").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "a").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let session_id = format!("k1-session-{}", uniq());
    // A long-running run in flight holds the connection open from the
    // gateway's side, as a live agent does.
    deliver_credentialed_run(&hosted, &org, &executor_id, &session_id, &link).await;

    revoke(&hosted, &org, &executor_id).await;
    let revoked_at = Instant::now();
    let after = hosted
        .enqueue(
            &org.org_id,
            &executor_id,
            &session_id,
            "get_session_diff",
            json!({ "session_id": session_id }),
            None,
        )
        .await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    // Give the dispatcher every chance to deliver the later command.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let delivered_after = link.delivered().await.iter().any(|d| d.command_id == after);
    let after_state = hosted.command_state(&after).await;
    hosted.record(format!(
        "closed={closed} (after {:?}) delivered_after={delivered_after} after_state={after_state:?}",
        revoked_at.elapsed()
    ));
    assert!(
        !delivered_after,
        "a command enqueued after the revocation must never be delivered on the revoked \
         connection"
    );
    assert!(
        closed,
        "the gateway must close a revoked executor's live connection"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Item 3: a per-session VM identity and the pool
// ---------------------------------------------------------------------------

/// Redeem the bootstrap token `/vm-sessions/launch` mints for a per-session VM
/// of `session_id` (its production scope,
/// [`ah_rest_server::handlers::vm_sessions::vm_session_bootstrap_scope`]) at
/// `POST /api/v1/executors/enroll`, as the VM's enrollment daemon redeems it.
async fn redeem_session_vm_token(
    hosted: &Hosted,
    org: &Org,
    vm_name: &str,
    session_id: &str,
) -> Response {
    let scope = ah_rest_server::handlers::vm_sessions::vm_session_bootstrap_scope(
        vm_name,
        &org.org_id,
        Some("ah-local-default".to_string()),
        session_id,
        None,
        None,
    );
    let minted = hosted.enrollment.token_issuer.mint(scope).expect("mint the VM's token");
    hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            json!({
                "method": "jwt_token",
                "proof": { "token": minted.token },
                "vm_id": vm_name,
            }),
        )
        .await
}

/// [`redeem_session_vm_token`], which must succeed: the VM's executor id and
/// SVID.
async fn enroll_session_vm(
    hosted: &Hosted,
    org: &Org,
    vm_name: &str,
    session_id: &str,
) -> (String, Svid) {
    let enrolled = redeem_session_vm_token(hosted, org, vm_name, session_id).await;
    assert_eq!(
        enrolled.status,
        StatusCode::OK,
        "the VM redeems its token: {}",
        enrolled.text
    );
    (
        enrolled.body["vm_id"].as_str().expect("vm_id").to_string(),
        svid_from_enroll_response(&enrolled.body),
    )
}

/// A per-session VM's identity is not an executor of the organization's pool:
/// another member's task, placed with no executor named, is never placed on
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_vm_identity_never_joins_the_pool() {
    let hosted = Hosted::new("session-vm-not-in-pool").await;
    let org = hosted.seed_org().await;
    let other_member = hosted.seed_user(&org.org_id, &org.team_id, "member").await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let vm_session = format!("vm-session-{vm_name}-{}", uniq());
    let (vm_executor_id, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &vm_session).await;
    let link = hosted.connect(&vm_executor_id, &org.org_id, &vm_svid).await;

    // Another member creates a task naming no executor.
    let created = hosted
        .post(
            "/api/v1/tasks",
            Some((&other_member, &org)),
            json!({
                "prompt": "k1 another member's task",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": format!("/k1-ws-{}/task", uniq()),
                "working_copy_mode": "in_place",
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "k1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let delivered = link.delivered().await;
    hosted.record(format!(
        "member={} create={} delivered={delivered:?}",
        other_member.user_id, created.status
    ));
    assert!(
        delivered.is_empty(),
        "another member's task must never be delivered to a per-session VM: {delivered:?}"
    );
    assert_ne!(
        created.status,
        StatusCode::CREATED,
        "a task with no pool executor must not be placed: {}",
        created.text
    );

    // Pinned to the VM's executor id, still nothing.
    let pinned = hosted
        .post(
            "/api/v1/tasks",
            Some((&other_member, &org)),
            json!({
                "prompt": "k1 a task naming the VM",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": format!("/k1-ws-{}/task", uniq()),
                "working_copy_mode": "in_place",
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "k1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"},
                "labels": {"agentHarbor.executorId": vm_executor_id}
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_ne!(
        pinned.status,
        StatusCode::CREATED,
        "a task pinned to a per-session VM must not be placed on it: {}",
        pinned.text
    );
    assert!(
        link.delivered().await.is_empty(),
        "nothing may be delivered to a per-session VM but its own session's work"
    );

    // A per-session VM cannot take a pool executor's id, nor the other way
    // round.
    let (pool_executor_id, _pool_svid) = hosted.seed_pool_executor(&org, "pool").await;
    let taken =
        redeem_session_vm_token(&hosted, &org, &pool_executor_id, "vm-session-takeover").await;
    hosted.record(format!("takeover={} {}", taken.status, taken.text));
    assert_eq!(
        taken.status,
        StatusCode::CONFLICT,
        "a per-session VM must not enroll under a pool executor's id: {}",
        taken.text
    );
    assert_eq!(taken.body["error"], "executor_id_in_use", "{}", taken.text);
    hosted.finish().await;
}

/// A per-session VM's identity is delivered nothing but its own session's
/// work: a command for another session is refused at dispatch (terminal) and
/// never reaches it, the credential grant of such a command is not released
/// to it, and its own session's command is delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_identity_gets_only_its_own_sessions_work() {
    let hosted = Hosted::new("session-vm-own-work-only").await;
    let org = hosted.seed_org().await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let own_session = format!("vm-session-{vm_name}-own");
    let other_session = format!("k1-other-session-{}", uniq());
    let (vm_executor_id, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &own_session).await;
    let link = hosted.connect(&vm_executor_id, &org.org_id, &vm_svid).await;

    let own = hosted
        .enqueue(
            &org.org_id,
            &vm_executor_id,
            &own_session,
            "get_session_diff",
            json!({ "session_id": own_session }),
            None,
        )
        .await;
    let other = hosted
        .enqueue(
            &org.org_id,
            &vm_executor_id,
            &other_session,
            "get_session_diff",
            json!({ "session_id": other_session }),
            None,
        )
        .await;
    let other_run = uuid::Uuid::new_v4().to_string();
    let sealed = credential_grant(&org.org_id, &vm_executor_id, &other_run);
    {
        let command = EnqueueCommand {
            command_id: other_run.clone(),
            executor_id: vm_executor_id.clone(),
            cell_id: DEFAULT_CELL_ID.to_string(),
            shard_id: shard_id_for(&org.org_id, "session", &other_session),
            org_id: org.org_id.clone(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: Some(
                json!({
                    "session_id": other_session,
                    "agent": "codex",
                    "credential_reference": sealed.reference,
                })
                .to_string(),
            ),
            idempotent: false,
            priority: 0,
            expires_in_secs: Some(600),
        };
        let worker = any_pool(&hosted.worker_url).await;
        CommandStore::new(&worker)
            .enqueue_with_credential_grant(
                &command,
                &NewCredentialGrant {
                    secret_sha256: &sealed.secret_sha256,
                    sealed_bundle: &sealed.sealed_bundle,
                },
            )
            .await
            .expect("enqueue another session's credentialed run");
        worker.close().await;
    }
    link.wait_delivered(&own).await;
    // Every command has had several dispatch passes.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let redemption = link
        .ask(&ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id: other_run.clone(),
            reference: sealed.reference.clone(),
        }))
        .await;
    let delivered = link.delivered().await;
    let other_state = hosted.command_state(&other).await;
    let other_run_state = hosted.command_state(&other_run).await;
    hosted.record(format!(
        "delivered={delivered:?} other={other_state:?} other_run={other_run_state:?}          redemption={redemption:?}"
    ));
    assert!(
        delivered.iter().all(|d| d.session_id.as_deref() == Some(own_session.as_str())),
        "only the VM's own session's work may reach it: {delivered:?}"
    );
    assert!(
        matches!(other_state, Some(state) if state.is_terminal()),
        "another session's command is refused for good, not left to retry: {other_state:?}"
    );
    assert!(
        matches!(other_run_state, Some(state) if state.is_terminal()),
        "another session's run is refused for good: {other_run_state:?}"
    );
    assert!(
        !matches!(redemption, Ok(Some(ControlMessage::CredentialsRedeemed(_)))),
        "another session's credentials must never be released to a per-session VM:          {redemption:?}"
    );
    hosted.finish().await;
}

/// A per-session VM's identity lives no longer than its session: it renews
/// while the session is live, and not once the session has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_identity_renews_only_while_its_session_is_live() {
    let hosted = Hosted::new("session-vm-renewal-bounded").await;
    let org = hosted.seed_org().await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let session_id = format!("vm-session-{vm_name}-bounded");
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES ($1, 'running', $2, $3::uuid)",
    )
    .bind(&session_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&org.org_id)
    .execute(&hosted.admin)
    .await
    .expect("seed the VM's session");
    let (_, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &session_id).await;

    let live = hosted.renew_with_proof(&org, &vm_svid).await;
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = $1")
        .bind(&session_id)
        .execute(&hosted.admin)
        .await
        .expect("end the session");
    let renewed = svid_from_enroll_response(&live.body);
    let ended = hosted.renew_with_proof(&org, &renewed).await;
    hosted.record(format!(
        "live={} {} ended={} {}",
        live.status, live.text, ended.status, ended.text
    ));
    assert_eq!(
        live.status,
        StatusCode::OK,
        "renewal while live: {}",
        live.text
    );
    assert_eq!(
        ended.status,
        StatusCode::UNAUTHORIZED,
        "a session-scoped identity must not renew past its session: {}",
        ended.text
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Review: renewal and revocation serialize
// ---------------------------------------------------------------------------

/// Hold the issuance lock of `org`'s executor `executor_id` in a transaction
/// of the admin login ([`ah_local_db::IssuedSvidStore::lock_identity_on`]), as
/// an issuance or revocation of that identity in flight holds it.
async fn hold_identity_lock(
    hosted: &Hosted,
    org: &Org,
    executor_id: &str,
) -> sqlx::Transaction<'static, sqlx::Any> {
    let mut held = hosted.admin.begin().await.expect("begin the holding transaction");
    ah_local_db::IssuedSvidStore::lock_identity_on(&mut held, &org.org_id, executor_id)
        .await
        .expect("take the identity's issuance lock");
    held
}

/// Wait until some statement of this database waits for an advisory lock.
async fn wait_for_a_lock_waiter(hosted: &Hosted) {
    timeout(STEP_TIMEOUT, async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_catalog.pg_locks \
                 WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_catalog.pg_database \
                                   WHERE datname = current_database())",
            )
            .fetch_one(&hosted.admin)
            .await
            .expect("read pg_locks");
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a request must wait for the identity's issuance lock");
}

async fn live_serials(hosted: &Hosted, org: &Org, executor_id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT serial_hex FROM issued_svids \
         WHERE tenant = $1 AND vm_id = $2 AND revoked_at IS NULL ORDER BY serial_hex",
    )
    .bind(&org.org_id)
    .bind(executor_id)
    .fetch_all(&hosted.admin)
    .await
    .expect("read the executor's live issuances")
}

/// A renewal and a revocation of one identity serialize, whichever comes
/// first, so no renewed serial outlives the revocation:
///
/// - a renewal that read the SVID as live and then waited while a revocation
///   committed is refused (it re-reads the row once it holds the lock);
/// - a revocation that waited while a renewal was being recorded revokes the
///   renewed serial too;
/// - a revoked SVID does not renew afterwards.
///
/// Without the lock, the renewal's new serial is inserted after the revoking
/// UPDATE took its snapshot (READ COMMITTED), and stays live.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_renewal_racing_a_revocation_never_outlives_it() {
    let hosted = Hosted::new("renewal-races-revocation").await;
    let org = hosted.seed_org().await;

    // A renewal waits for a revocation in flight, which then commits.
    let (first_id, first) = hosted.seed_pool_executor(&org, "renewal-waits").await;
    let held = hold_identity_lock(&hosted, &org, &first_id).await;
    let renewal = hosted.renew_with_proof(&org, &first);
    let revocation = async {
        let mut held = held;
        wait_for_a_lock_waiter(&hosted).await;
        ah_local_db::IssuedSvidStore::revoke_by_tenant_and_vm_on(
            &mut held,
            &org.org_id,
            &first_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .expect("revoke while the renewal waits");
        held.commit().await.expect("commit the revocation");
    };
    let (renewed_after_revocation, ()) = tokio::join!(renewal, revocation);
    let first_live = live_serials(&hosted, &org, &first_id).await;
    let renewed_revoked = hosted.renew_with_proof(&org, &first).await;

    // A revocation waits for a renewal being recorded, which then commits.
    let (second_id, _second) = hosted.seed_pool_executor(&org, "revocation-waits").await;
    // Hold the lock as a renewal recording its new serial holds it, revoke
    // over the REST route meanwhile, and only then let that row commit.
    let mut held = hold_identity_lock(&hosted, &org, &second_id).await;
    let in_flight = issue_leaf(&hosted.ca, &executor_spiffe_id(&second_id), &[], true);
    let now = chrono::Utc::now().timestamp();
    ah_local_db::IssuedSvidStore::record_issued_on(
        &mut held,
        &ah_local_db::IssuedSvidRow {
            serial_hex: in_flight.serial_hex.clone(),
            tenant: org.org_id.clone(),
            team_id: Some(org.team_id.clone()),
            owner_user_id: None,
            project: None,
            vm_id: second_id.clone(),
            spiffe_id: executor_spiffe_id(&second_id),
            issued_at: now,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        },
    )
    .await
    .expect("record the in-flight renewal's serial");
    let revoking = revoke(&hosted, &org, &second_id);
    let commit = async {
        wait_for_a_lock_waiter(&hosted).await;
        held.commit().await.expect("commit the in-flight renewal");
    };
    let ((), ()) = tokio::join!(revoking, commit);
    let second_live = live_serials(&hosted, &org, &second_id).await;

    hosted.record(format!(
        "renewal_after_revocation={} {} first_live={first_live:?} renewed_revoked={} \
         in_flight={} second_live={second_live:?}",
        renewed_after_revocation.status,
        renewed_after_revocation.text,
        renewed_revoked.status,
        in_flight.serial_hex
    ));
    assert_eq!(
        renewed_after_revocation.status,
        StatusCode::UNAUTHORIZED,
        "a renewal that waited for a revocation must see it: {}",
        renewed_after_revocation.text
    );
    assert_eq!(
        renewed_after_revocation.body["error"], "renewal_refused",
        "{}",
        renewed_after_revocation.text
    );
    assert!(
        first_live.is_empty(),
        "no serial of a revoked executor may stay live: {first_live:?}"
    );
    assert_eq!(
        renewed_revoked.status,
        StatusCode::UNAUTHORIZED,
        "a revoked SVID must not renew: {}",
        renewed_revoked.text
    );
    assert!(
        second_live.is_empty(),
        "a revocation that waited for a renewal must revoke the renewed serial too: \
         {second_live:?}"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Review: recording-upload tokens on the dedicated gateway
// ---------------------------------------------------------------------------

/// A session of `org`, placed on `executor_id` with the placement `status`;
/// returns the session id and the id it runs as on the executor.
async fn place_session(
    hosted: &Hosted,
    org: &Org,
    executor_id: &str,
    status: &str,
) -> (String, String) {
    let session_id = format!("k1-placed-{}", uniq());
    let executor_session_id = format!("{session_id}-on-executor");
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES ($1, 'running', $2, $3::uuid)",
    )
    .bind(&session_id)
    .bind(&now)
    .bind(&org.org_id)
    .execute(&hosted.admin)
    .await
    .expect("seed the session");
    sqlx::query(
        "INSERT INTO hosted_executor_assignments (session_id, org_id, executor_id, \
           executor_session_id, command_id, request_payload, status, assigned_at, updated_at, \
           team_id) \
         VALUES ($1, $2, $3, $4, $5, '{}', $6, $7, $7, $8)",
    )
    .bind(&session_id)
    .bind(&org.org_id)
    .bind(executor_id)
    .bind(&executor_session_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(status)
    .bind(&now)
    .bind(&org.team_id)
    .execute(&hosted.admin)
    .await
    .expect("place the session");
    (session_id, executor_session_id)
}

/// A dedicated hosted gateway issues an executor the recording-upload token of
/// a session placed live on it, through the session-placement predicate
/// (`executor_session_placement_is_live`), while its login still reads no
/// placement row. It refuses an ended placement, a session placed on another
/// executor, a session of another organization naming the same executor id,
/// and a session that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_dedicated_gateway_issues_recording_tokens_only_for_live_placements_on_it() {
    use ah_connectivity::control_messages::IssueRecordingUploadToken;

    let hosted = Hosted::new("gateway-recording-tokens").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "recording").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let (other_executor, _) = hosted.seed_pool_executor(&org, "elsewhere").await;
    let other_org = hosted.seed_org().await;

    let (live, live_on_executor) = place_session(&hosted, &org, &executor_id, "running").await;
    let (assigned, _) = place_session(&hosted, &org, &executor_id, "assigned").await;
    let (ended, _) = place_session(&hosted, &org, &executor_id, "succeeded").await;
    let (elsewhere, _) = place_session(&hosted, &org, &other_executor, "running").await;
    let (foreign, _) = place_session(&hosted, &other_org, &executor_id, "running").await;
    let unknown = format!("k1-never-placed-{}", uniq());

    let mut answers = Vec::new();
    for (label, session_id) in [
        ("live", &live),
        ("live-on-executor", &live_on_executor),
        ("assigned", &assigned),
        ("ended", &ended),
        ("elsewhere", &elsewhere),
        ("foreign", &foreign),
        ("unknown", &unknown),
    ] {
        let answer = link
            .ask(&ControlMessage::IssueRecordingUploadToken(
                IssueRecordingUploadToken {
                    session_id: session_id.clone(),
                },
            ))
            .await;
        answers.push((label, session_id.clone(), answer));
    }
    let direct = sqlx::query("SELECT 1 FROM hosted_executor_assignments LIMIT 1")
        .execute(hosted.gateway_db.pool())
        .await
        .map(|_| ())
        .map_err(|error| error.to_string());
    hosted.record(format!(
        "answers={answers:?} gateway_direct_read={direct:?}"
    ));

    for (label, session_id, answer) in &answers {
        let issued = matches!(
            answer,
            Ok(Some(ControlMessage::RecordingUploadTokenIssued(_)))
        );
        let expected = matches!(*label, "live" | "live-on-executor" | "assigned");
        assert_eq!(
            issued, expected,
            "{label} session {session_id}: issued={issued}, expected {expected}: {answer:?}"
        );
        if let Ok(Some(ControlMessage::RecordingUploadTokenIssued(issued))) = answer {
            let claims = hosted.recording_tokens.validate(&issued.token).expect("a valid token");
            assert_eq!(
                (
                    claims.sid.as_str(),
                    claims.executor_id.as_str(),
                    claims.org_id.as_str()
                ),
                (
                    session_id.as_str(),
                    executor_id.as_str(),
                    org.org_id.as_str()
                ),
                "the token names the session, the executor and its organization"
            );
        } else {
            assert!(
                matches!(
                    answer,
                    Ok(Some(ControlMessage::RecordingUploadTokenRefused(_)))
                ),
                "{label}: a refusal, not a broken stream: {answer:?}"
            );
        }
    }
    assert!(
        direct.as_ref().is_err_and(|error| error.contains("permission denied")),
        "the gateway login must not read the placement rows directly: {direct:?}"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Identity-Lifetimes.md: an expired identity is renewed, a revoked one is not
// ---------------------------------------------------------------------------

/// The identity directory a daemon's bootstrap redemption writes for `svid`,
/// and the production renewal over it (`ah_cli::server::svid_renewal`).
fn identity_on_disk(
    hosted: &Hosted,
    org: &Org,
    svid: &Svid,
) -> (
    tempfile::TempDir,
    ah_cli::server::svid_renewal::RenewableIdentity,
) {
    let dir = tempfile::tempdir().expect("identity dir");
    std::fs::write(dir.path().join("cert.pem"), cert_pem(&svid.cert_der))
        .expect("write the certificate");
    std::fs::write(dir.path().join("key.pem"), key_pem(&svid.key_der)).expect("write the key");
    std::fs::write(dir.path().join("ca.pem"), hosted.ca.cert.pem()).expect("write the CA");
    let identity = ah_cli::server::svid_renewal::RenewableIdentity::in_identity_dir(
        dir.path(),
        hosted.base.clone(),
        org.org_id.clone(),
    );
    (dir, identity)
}

/// The SVID an identity directory holds now.
fn svid_on_disk(dir: &Path) -> Svid {
    let cert = std::fs::read_to_string(dir.join("cert.pem")).expect("read the certificate");
    let key = std::fs::read_to_string(dir.join("key.pem")).expect("read the key");
    let cert_der = rustls_pemfile::certs(&mut cert.as_bytes())
        .next()
        .expect("a certificate")
        .expect("decode the certificate")
        .as_ref()
        .to_vec();
    let serial_hex = {
        use x509_parser::prelude::FromDer as _;
        let (_, parsed) =
            x509_parser::certificate::X509Certificate::from_der(&cert_der).expect("parse");
        parsed.raw_serial_as_string().to_ascii_lowercase().replace(':', "")
    };
    let key_der = rustls_pemfile::private_key(&mut key.as_bytes())
        .expect("decode the key")
        .expect("a private key")
        .secret_der()
        .to_vec();
    Svid {
        cert_der,
        key_der,
        serial_hex,
    }
}

/// Mark the issuance of `serial_hex` expired, as if the executor stayed away
/// past its SVID's lifetime.
async fn expire_issuance(hosted: &Hosted, serial_hex: &str) {
    sqlx::query("UPDATE issued_svids SET expires_at = $1 WHERE serial_hex = $2")
        .bind(chrono::Utc::now().timestamp() - 1)
        .bind(serial_hex)
        .execute(&hosted.admin)
        .await
        .expect("expire the SVID");
}

/// Whether the gateway admits `svid` as `executor_id` of `org_id`: the mTLS
/// handshake completes and the `Hello` is answered with an authorized
/// `HelloAck`. Any failure on the way is a refusal.
async fn admitted(hosted: &Hosted, executor_id: &str, org_id: &str, svid: &Svid) -> bool {
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
    endpoint.set_default_client_config(executor_client_config(&hosted.ca, svid));
    let attempt = async {
        let connection = endpoint.connect(hosted.gateway_addr, "localhost").ok()?.await.ok()?;
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let hello = Hello::new(executor_id, AuthzContext::new(org_id.to_string()));
        send.write_all(&serde_json::to_vec(&ControlMessage::Hello(hello)).ok()?)
            .await
            .ok()?;
        send.finish().ok()?;
        let ack = recv.read_to_end(1024 * 1024).await.ok()?;
        let authorized = matches!(
            serde_json::from_slice::<ControlMessage>(&ack).ok()?,
            ControlMessage::HelloAck(ack) if ack.authorized
        );
        connection.close(0u32.into(), b"done");
        Some(authorized)
    };
    timeout(STEP_TIMEOUT, attempt).await.ok().flatten().unwrap_or(false)
}

/// Identity-Lifetimes.md §2: an executor that stayed disconnected past its
/// SVID's lifetime is not stranded. Its SVID expired while no connection
/// existed to renew it over (the 2026-11-10 incident), and was not revoked:
/// the daemon renews it over REST, proving possession of the expired key, and
/// the gateway admits the renewed certificate as the same executor. The
/// expired certificate itself is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_an_executor_disconnected_past_its_svid_lifetime_reconnects_as_itself() {
    let hosted = Hosted::new("expired-renews-on-reconnect").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "away").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    link.connection.close(0u32.into(), b"the hub dropped us");
    drop(link);

    // It stays away past its SVID's lifetime.
    expire_issuance(&hosted, &svid.serial_hex).await;
    let expired_admitted = admitted(&hosted, &executor_id, &org.org_id, &svid).await;

    let (dir, identity) = identity_on_disk(&hosted, &org, &svid);
    let renewed = identity.renew().await;
    hosted.record(format!("renewal of the expired SVID: {renewed:?}"));
    let renewed = renewed.expect("an expired, unrevoked SVID is renewed on reconnect");
    let current = svid_on_disk(dir.path());
    let row = ah_local_db::IssuedSvidStore::new(&hosted.admin)
        .get_by_serial(&renewed.serial_hex)
        .await
        .expect("read the renewed issuance")
        .expect("the renewal is recorded");
    let renewed_admitted = admitted(&hosted, &executor_id, &org.org_id, &current).await;

    assert!(
        !expired_admitted,
        "the expired SVID itself is still refused at the gateway"
    );
    assert_ne!(
        renewed.serial_hex, svid.serial_hex,
        "a renewal issues a new serial"
    );
    assert_eq!(
        current.serial_hex, renewed.serial_hex,
        "the daemon holds the renewal"
    );
    assert_eq!(row.vm_id, executor_id, "the renewal is the same executor");
    assert_eq!(row.spiffe_id, executor_spiffe_id(&executor_id));
    assert_eq!(row.tenant, org.org_id, "the renewal keeps its organization");
    assert_eq!(row.team_id.as_deref(), Some(org.team_id.as_str()));
    assert!(
        renewed_admitted,
        "the renewed SVID reconnects as the same executor"
    );
}

/// Identity-Lifetimes.md §2: revocation, not expiry, ends an identity. A
/// revoked executor's SVID is refused renewal, whether or not it has also
/// expired, and the gateway refuses it on reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_identity_is_refused_renewal_and_reconnect() {
    let hosted = Hosted::new("revoked-stays-revoked").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "revoked").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    revoke(&hosted, &org, &executor_id).await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    drop(link);

    let (dir, identity) = identity_on_disk(&hosted, &org, &svid);
    let unexpired = identity.renew().await;
    expire_issuance(&hosted, &svid.serial_hex).await;
    let expired = identity.renew().await;
    hosted.record(format!(
        "revoked renewals: unexpired={unexpired:?} expired={expired:?}"
    ));
    let reconnect = admitted(&hosted, &executor_id, &org.org_id, &svid).await;

    assert!(closed, "the revoked SVID's live connection is closed");
    assert!(unexpired.is_err(), "a revoked SVID is refused renewal");
    assert!(
        expired.is_err(),
        "a revoked SVID is refused renewal after it expired too"
    );
    assert_eq!(
        svid_on_disk(dir.path()).serial_hex,
        svid.serial_hex,
        "a refused renewal leaves the identity directory alone"
    );
    assert!(
        !reconnect,
        "the gateway refuses a revoked SVID on reconnect"
    );
}

/// Identity-Lifetimes.md §2 rule 4: only an identity's newest issuance is
/// renewed once it has expired. A superseded certificate's key renews
/// nothing, so an old key that leaked cannot mint a new identity, while the
/// executor's current one still renews.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_an_expired_superseded_svid_renews_nothing() {
    let hosted = Hosted::new("superseded-renews-nothing").await;
    let org = hosted.seed_org().await;
    let (_executor_id, svid) = hosted.seed_pool_executor(&org, "superseded").await;

    let (_old_dir, old_identity) = identity_on_disk(&hosted, &org, &svid);
    // A copy of the first identity, kept after the daemon renewed.
    let (_stale_dir, stale_identity) = identity_on_disk(&hosted, &org, &svid);
    let renewed = old_identity.renew().await.expect("the live SVID renews");

    expire_issuance(&hosted, &svid.serial_hex).await;
    expire_issuance(&hosted, &renewed.serial_hex).await;
    // A second apart: a renewal proof is spent by its signing second.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let stale = stale_identity.renew().await;
    let current = old_identity.renew().await;
    hosted.record(format!("superseded={stale:?} current={current:?}"));

    assert!(
        stale.is_err(),
        "an expired, superseded SVID renews nothing: {stale:?}"
    );
    assert!(
        current.is_ok(),
        "the identity's newest issuance renews after it expired: {current:?}"
    );
}
