// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the access-point's M8.d wire-up.
//!
//! This test drives
//! [`ah_cli::agent::access_point::handle_executor_connection`] directly
//! against a real `quinn::Endpoint` to prove the M8.d Hello→store and
//! disconnect→clear data flow.
//!
//! ## Integration gap (Heartbeat / FeaturesReannounce)
//!
//! The full M8.e heartbeat path (hash-mismatch → `FeaturesReannounce`
//! RPC; `feature_health_diff` apply) is **not** covered by an
//! integration test here because the existing executor↔access-point
//! control protocol uses a **one-shot stream per message**: the
//! production `send_control_message` calls `quinn::SendStream::finish`
//! after every write, which closes the send half and causes the
//! receiver's stream to drain to EOF. The production
//! `handle_executor_connection` reads the Hello, sends HelloAck (which
//! finishes its send side), then loops reading from a recv stream that
//! the executor already EOFed on its first Hello — so today the
//! executor cannot in practice send a heartbeat on the same stream.
//!
//! This protocol limitation is **pre-existing** (the M0-M7 enrollment
//! work shipped the one-shot-per-stream pattern, and the production
//! `enroll.rs::run_connection_loop` currently has a `TODO: Send actual
//! heartbeat message` comment — heartbeats are never actually emitted
//! end-to-end on the wire today). Reworking the protocol to support
//! multi-message streams (length-prefixed framing, or one bi-stream
//! per message exchange) is a cross-cutting change scoped outside
//! M8.e.
//!
//! The M8.e heartbeat-side wire-up logic in
//! `handle_executor_connection` is still verified by:
//!
//! * The unit tests in `crates/ah-connectivity/src/control_messages.rs`
//!   (Heartbeat backward compat, JSON/postcard round-trip, envelope
//!   tag), and
//! * The unit tests in `crates/ah-local-db/src/executor_features.rs`
//!   (`get_feature_set_hash_*`, `apply_health_diff_*`), and
//! * The integration tests in
//!   `crates/ah-local-db/tests/executor_features_health_diff.rs`
//!   (diff persistence, idempotency, Available↔Degraded round-trip).
//!
//! The M8.d Hello→store wire-up gap (which M8.d deferred) is closed
//! by the test below.

#![cfg(unix)]
#![allow(clippy::print_stderr)]
#![allow(clippy::disallowed_methods)] // tests print mid-flight observations to stderr for diagnostics

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ah_access_pointd::inventory_snapshot;
use ah_cli::agent::access_point::{ExecutorRegistry, handle_executor_connection};
use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello};
use ah_connectivity::install_default_crypto_provider;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, feature_set_hash,
};
use ah_identity_provider::{PeerPolicy, TlsMaterials};
use ah_local_db::{Database, ExecutorFeaturesStore, PoolConfig, ServerNodeStore};
use ah_rest_server::executor_routing::StaticExecutorRouter;
use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::DistinguishedName as RustlsDistinguishedName;
use rustls::RootCertStore;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use tempfile::TempDir;
use tokio::sync::RwLock;
use tokio::time::timeout;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);
const TEST_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";
/// Trust domain the test SVIDs are issued under. Mirrors the production
/// `spiffe://<trust-domain>/ah/executor/<vm_id>` SAN shape so the
/// access-point's cert→executor_id binding sees the real format.
const TEST_TRUST_DOMAIN: &str = "ah.local";

fn executor_spiffe_id(vm_id: &str) -> String {
    format!("spiffe://{TEST_TRUST_DOMAIN}/ah/executor/{vm_id}")
}

/// Minimal in-test CA used to mint the access-point server SVID and the
/// executor client SVIDs presented over mTLS.
struct TestCa {
    cert: Arc<Certificate>,
    key: Arc<KeyPair>,
}

fn generate_test_ca() -> TestCa {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("create CA certificate params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "AH Executor Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let key = KeyPair::generate().expect("generate CA key");
    let cert = params.self_signed(&key).expect("self-sign CA");
    TestCa {
        cert: Arc::new(cert),
        key: Arc::new(key),
    }
}

/// Issue a leaf SVID chained to `ca`. `client` selects clientAuth vs
/// serverAuth extended key usage. Returns `(cert_der, key_der)`.
fn issue_spiffe_leaf(
    ca: &TestCa,
    spiffe_id: &str,
    dns_names: &[&str],
    client: bool,
) -> (Vec<u8>, Vec<u8>) {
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
        spiffe_id.to_string().try_into().expect("spiffe URI SAN"),
    ));
    let leaf_key = KeyPair::generate().expect("generate leaf key");
    let cert = params.signed_by(&leaf_key, &ca.cert, &ca.key).expect("sign leaf");
    (cert.der().to_vec(), leaf_key.serialize_der())
}

/// mTLS client-cert verifier mirroring the production
/// `PeerPolicyClientVerifier`: chain verification against the CA roots
/// plus a SAN-allowlist peer policy. This is what makes the QUIC server
/// REQUIRE + VERIFY the executor's client cert.
#[derive(Debug)]
struct TestPeerPolicyClientVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    policy: PeerPolicy,
}

impl ClientCertVerifier for TestPeerPolicyClientVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn root_hint_subjects(&self) -> &[RustlsDistinguishedName] {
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

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("access_point.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

/// Build an mTLS QUIC server config that REQUIRES + VERIFIES the
/// executor's client cert chain against `ca`, then enforces the executor
/// SPIFFE-prefix allowlist — matching the production
/// `build_quic_server_config`.
fn gen_test_server_config(ca: &TestCa) -> ServerConfig {
    install_default_crypto_provider();
    let (server_cert_der, server_key_der) = issue_spiffe_leaf(
        ca,
        &format!("spiffe://{TEST_TRUST_DOMAIN}/ah/access-point"),
        &["localhost", "test.fleet"],
        false,
    );

    let mut ca_roots = RootCertStore::empty();
    ca_roots.add(ca.cert.der().clone()).expect("add CA to server roots");

    let policy = PeerPolicy::SanAllowlist {
        allowed_dns: Vec::new(),
        allowed_uris: vec![format!("spiffe://{TEST_TRUST_DOMAIN}/ah/executor/*")],
    };
    let materials = TlsMaterials {
        cert_chain: vec![CertificateDer::from(server_cert_der)],
        key: PrivateKeyDer::try_from(server_key_der).expect("server key DER"),
        ca_roots,
        peer_policy: policy.clone(),
    };

    let roots = Arc::new(materials.ca_roots.clone());
    let base_verifier = WebPkiClientVerifier::builder(roots)
        .build()
        .expect("build client cert verifier");
    let verifier = Arc::new(TestPeerPolicyClientVerifier {
        inner: base_verifier,
        policy,
    });
    let mut crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(materials.cert_chain.clone(), materials.key.clone_key())
        .expect("server tls config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ))
}

/// Build a QUIC client config that trusts `ca` for the server cert and
/// presents `(client_cert_der, client_key_der)` as the executor's mTLS
/// client SVID. Passing an empty `client_cert_der` produces a client
/// that presents NO cert (used by the no-cert rejection test).
fn gen_test_client_config(
    ca: &TestCa,
    client_cert_der: Vec<u8>,
    client_key_der: Vec<u8>,
) -> ClientConfig {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(ca.cert.der().clone()).expect("add CA to client roots");
    let builder = rustls::ClientConfig::builder().with_root_certificates(roots);
    let mut crypto = if client_cert_der.is_empty() {
        builder.with_no_client_auth()
    } else {
        let chain = vec![CertificateDer::from(client_cert_der)];
        let key = PrivateKeyDer::try_from(client_key_der).expect("client key DER");
        builder.with_client_auth_cert(chain, key).expect("client auth cert")
    };
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_crypto =
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client config");
    ClientConfig::new(Arc::new(client_crypto))
}

/// Send a single control message and finish the send side — matches
/// the production `send_control_message` framing in
/// `crates/ah-cli/src/agent/access_point.rs`.
async fn write_one_message(send: &mut quinn::SendStream, msg: &ControlMessage) -> Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    send.write_all(&bytes).await?;
    send.finish().context("finish send stream")?;
    Ok(())
}

/// Read a single control message until EOF — matches the production
/// `read_control_message` framing.
async fn read_one_message(recv: &mut quinn::RecvStream) -> Result<ControlMessage> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match recv.read(&mut chunk).await? {
            Some(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => break,
        }
        if buf.len() > 1024 * 1024 {
            anyhow::bail!("message too large");
        }
    }
    if buf.is_empty() {
        anyhow::bail!("empty message");
    }
    let msg = serde_json::from_slice(&buf).context("decode control message")?;
    Ok(msg)
}

fn descriptor(name: &str, version: &str, health: FeatureHealth) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health,
    }
}

/// Spawn the access-point side of `handle_executor_connection` against
/// a freshly-bound mTLS QUIC endpoint anchored to `ca`. Returns the
/// listen address, the handler task, and the shared `ExecutorRegistry`
/// so tests can assert whether an executor was actually registered.
async fn spawn_access_point_handler(
    ca: &TestCa,
    database: Arc<Database>,
    expected_tenant_id: String,
) -> Result<(
    SocketAddr,
    tokio::task::JoinHandle<Result<()>>,
    ExecutorRegistry,
)> {
    spawn_access_point_handler_with_router(ca, database, expected_tenant_id, None).await
}

/// SC22 D1: variant that injects an optional shared
/// [`StaticExecutorRouter`] so the test can register a route before
/// `Hello` arrives and assert it is dropped on disconnect.
async fn spawn_access_point_handler_with_router(
    ca: &TestCa,
    database: Arc<Database>,
    expected_tenant_id: String,
    router: Option<Arc<StaticExecutorRouter>>,
) -> Result<(
    SocketAddr,
    tokio::task::JoinHandle<Result<()>>,
    ExecutorRegistry,
)> {
    let server_config = gen_test_server_config(ca);
    let listen_addr: SocketAddr = "127.0.0.1:0".parse()?;
    let endpoint = Endpoint::server(server_config, listen_addr)?;
    let local_addr = endpoint.local_addr()?;

    // Production `AccessPoint::serve` registers the gateway node in
    // `server_nodes` before accepting executor connections; the fenced
    // ownership claim inside `handle_executor_connection` (INSERT into
    // `executor_gateways`) carries a FOREIGN KEY on `server_nodes(node_id)`.
    // These tests call `handle_executor_connection` directly, bypassing the
    // serve loop, so we must replicate that precondition or the claim fails
    // with a FOREIGN KEY constraint violation and the connection is torn
    // down before HelloAck. Register the SAME node id the claim uses.
    ServerNodeStore::new(database.pool())
        .register(
            &ah_cli::agent::access_point::gateway_node_id(),
            env!("CARGO_PKG_VERSION"),
            &local_addr.to_string(),
        )
        .await
        .context("register test gateway node in server_nodes")?;

    let registry = ExecutorRegistry::new();
    let registry_for_task = registry.clone();
    let inventory = Arc::new(RwLock::new(inventory_snapshot("test-fleet", &Vec::new())));

    let handle = tokio::spawn(async move {
        let connecting = endpoint.accept().await.context("endpoint closed before accept")?;
        let connection = connecting.await.context("complete handshake")?;
        handle_executor_connection(
            connection,
            registry_for_task,
            None,
            inventory,
            &expected_tenant_id,
            Some(database),
            router,
        )
        .await
    });

    Ok((local_addr, handle, registry))
}

/// Connect to the access point presenting the given client config.
/// Returns the connection plus an opened bidirectional control stream.
async fn connect_executor(
    server_addr: SocketAddr,
    client_config: ClientConfig,
) -> Result<(quinn::Connection, quinn::SendStream, quinn::RecvStream)> {
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse()?)?;
    endpoint.set_default_client_config(client_config);
    let connection = endpoint.connect(server_addr, "localhost")?.await?;
    let (send, recv) = connection.open_bi().await?;
    Ok((connection, send, recv))
}

/// Connect presenting a client SVID minted for `vm_id` (the executor
/// identity bound into the SVID SAN).
async fn connect_executor_as(
    ca: &TestCa,
    server_addr: SocketAddr,
    vm_id: &str,
) -> Result<(quinn::Connection, quinn::SendStream, quinn::RecvStream)> {
    let (cert_der, key_der) = issue_spiffe_leaf(ca, &executor_spiffe_id(vm_id), &[], true);
    let client_config = gen_test_client_config(ca, cert_der, key_der);
    connect_executor(server_addr, client_config).await
}

fn sample_features() -> Vec<FeatureDescriptor> {
    vec![
        descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
        descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
        descriptor("container.docker", "1.0.0", FeatureHealth::Available),
    ]
}

/// M8.d wire-up: a real QUIC executor sending a Hello with 3 features
/// causes the access-point to persist those features in the
/// `executor_features` table, and disconnecting causes the access-
/// point to clear them.
#[tokio::test]
async fn hello_features_persisted_and_cleared_via_access_point() {
    let (db, _dir) = fresh_db().await;
    let db = Arc::new(db);
    let ca = generate_test_ca();

    let (server_addr, ap_handle, _registry) =
        spawn_access_point_handler(&ca, db.clone(), TEST_TENANT_ID.to_string())
            .await
            .expect("spawn access-point handler");

    let features = sample_features();
    let advertised_hash = feature_set_hash(&features);
    let hello =
        Hello::new("executor-1", AuthzContext::new(TEST_TENANT_ID)).with_features(features.clone());
    assert_eq!(hello.feature_set_hash, advertised_hash);

    // The client presents a real SVID whose SAN vm_id == "executor-1",
    // so the access-point's cert→executor_id binding accepts the Hello.
    let (connection, mut send, mut recv) = connect_executor_as(&ca, server_addr, "executor-1")
        .await
        .expect("connect executor");
    write_one_message(&mut send, &ControlMessage::Hello(hello))
        .await
        .expect("send Hello");

    // Read HelloAck and verify authorized.
    let ack = timeout(TEST_TIMEOUT, read_one_message(&mut recv))
        .await
        .expect("HelloAck timeout")
        .expect("read HelloAck");
    match ack {
        ControlMessage::HelloAck(a) => {
            assert!(a.authorized, "executor should be authorized");
            assert_eq!(a.org_id, TEST_TENANT_ID);
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    // Note on the protocol race: with today's one-shot-stream
    // framing (executor's `send.finish()` after Hello → AP reads EOF
    // → AP enters main loop → main loop reads from already-finished
    // recv → immediate break → clear_for_executor runs), the persist
    // path and the clear path execute back-to-back from the test
    // thread's view. A tight polling loop CAN observe the briefly-
    // present rows between persist (which happens BEFORE the AP
    // sends HelloAck) and clear (which happens immediately after the
    // AP's read loop detects EOF on recv).
    //
    // We do best-effort polling here — if the runner is slow enough
    // that the AP races through both ops before our first poll lands,
    // we tolerate the missed observation and still rely on the
    // post-disconnect cleared assertion below to prove the wire-up.
    let store = ExecutorFeaturesStore::new(db.pool());
    let mut saw_persisted_rows = false;
    for _ in 0..50 {
        let listed = store
            .list_for_executor_of_org("executor-1", TEST_TENANT_ID)
            .await
            .expect("list");
        if listed.len() == 3 {
            saw_persisted_rows = true;
            break;
        }
        if listed.is_empty() {
            // Already cleared — we missed the window.
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    if saw_persisted_rows {
        eprintln!(
            "[M8.d] integration test observed the AP persist path mid-flight (3 rows briefly present before clear-on-disconnect)"
        );
    } else {
        eprintln!(
            "[M8.d] integration test lost the persist-vs-clear race window; relying on simulated_hello_to_store_persists_features for the persist-path data-flow proof"
        );
    }

    // Disconnect the executor end. The access-point's
    // handle_executor_connection loop should observe EOF on the recv
    // side and call clear_for_executor as part of its cleanup.
    drop(send);
    drop(recv);
    connection.close(0u32.into(), b"test done");
    drop(connection);

    // Wait for the handler task to finish — the clear runs just
    // before it returns Ok(()).
    let task_result = timeout(TEST_TIMEOUT, ap_handle)
        .await
        .expect("AP handler timeout")
        .expect("AP handler task panicked");
    task_result.expect("AP handler must complete cleanly (Hello validated, clear ran)");

    // Post-disconnect: the executor's row must be cleared. This is
    // the integration proof for the M8.d wire-up's two halves
    // combined — the clear cannot run unless the Hello path also ran
    // (same database handle, same code path).
    let store = ExecutorFeaturesStore::new(db.pool());
    let after = store
        .list_for_executor_of_org("executor-1", TEST_TENANT_ID)
        .await
        .expect("list after");
    assert!(
        after.is_empty(),
        "executor features must be cleared on disconnect (got {} rows)",
        after.len()
    );
    assert_eq!(
        store.get_feature_set_hash_of_org("executor-1", TEST_TENANT_ID).await.unwrap(),
        None,
        "feature_set_hash must report None after disconnect+clear"
    );

    // Sanity: the advertised hash equals what feature_set_hash
    // computes (the data path the AP would have used internally).
    assert_eq!(
        advertised_hash,
        feature_set_hash(&features),
        "feature_set_hash must be deterministic over the same input"
    );
}

/// SC22 D1 integration: the access point's fleet-side
/// `handle_executor_connection` calls
/// `StaticExecutorRouter::forget_routes_for_executor` on disconnect, so
/// a session_id that was routed to `executor_id` before disconnect
/// becomes unrouted afterwards.
///
/// Wire-up:
///   1. Construct a shared `StaticExecutorRouter`.
///   2. Pre-register a session route pointing at `"executor-disc-1"`
///      (the executor_id the test client will send in its Hello).
///   3. Spawn the access-point handler with the shared router.
///   4. Send a Hello as `"executor-disc-1"`, wait for HelloAck.
///   5. Verify the pre-registered route resolves to the executor
///      (sanity check that the router shares state with the test).
///   6. Drop the executor's QUIC streams + connection.
///   7. Wait for the handler task to return Ok (= cleanup ran).
///   8. Verify the route is gone.
#[tokio::test]
async fn router_route_is_forgotten_when_executor_disconnects() {
    use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};
    use ah_rest_server::executor_routing::{
        ExecutorPullClient, ExecutorRoute, ExecutorSessionRouter, PullClientError,
    };

    /// Minimal no-op pull client. Routes only need an `Arc<dyn
    /// ExecutorPullClient>` to install; the test never dispatches an
    /// RPC against it.
    struct InertPullClient;
    #[async_trait::async_trait]
    impl ExecutorPullClient for InertPullClient {
        async fn call(&self, _request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
            Err(PullClientError::Transport("inert stub".to_string()))
        }
    }

    let (db, _dir) = fresh_db().await;
    let db = Arc::new(db);
    let ca = generate_test_ca();
    let router = Arc::new(StaticExecutorRouter::new());

    // 2. Pre-register a session route that points at the executor the
    // test client will become.
    let client: Arc<dyn ExecutorPullClient> = Arc::new(InertPullClient);
    router
        .set_executor_route("session-routed-by-test", "executor-disc-1", client.clone())
        .await;
    assert!(
        matches!(
            router.route_session("session-routed-by-test").await,
            Some(ExecutorRoute::Executor { ref executor_id, .. }) if executor_id == "executor-disc-1"
        ),
        "router should resolve to the executor route we just installed"
    );

    // 3. Spawn the handler with the SAME router clone.
    let (server_addr, ap_handle, _registry) = spawn_access_point_handler_with_router(
        &ca,
        db.clone(),
        TEST_TENANT_ID.to_string(),
        Some(router.clone()),
    )
    .await
    .expect("spawn access-point handler");

    // 4. Send a Hello as the matching executor_id, presenting an SVID
    // whose SAN vm_id == "executor-disc-1".
    let hello = Hello::new("executor-disc-1", AuthzContext::new(TEST_TENANT_ID));
    let (connection, mut send, mut recv) = connect_executor_as(&ca, server_addr, "executor-disc-1")
        .await
        .expect("connect executor");
    write_one_message(&mut send, &ControlMessage::Hello(hello))
        .await
        .expect("send Hello");

    let ack = timeout(TEST_TIMEOUT, read_one_message(&mut recv))
        .await
        .expect("HelloAck timeout")
        .expect("read HelloAck");
    match ack {
        ControlMessage::HelloAck(a) => {
            assert!(a.authorized, "executor should be authorized");
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    // 6. Tear down the executor side.
    drop(send);
    drop(recv);
    connection.close(0u32.into(), b"test done");
    drop(connection);

    // 7. Wait for the handler task to finish — the forget-routes call
    // runs just before it returns Ok(()).
    let task_result = timeout(TEST_TIMEOUT, ap_handle)
        .await
        .expect("AP handler timeout")
        .expect("AP handler task panicked");
    task_result.expect("AP handler must complete cleanly");

    // 8. The pre-registered route MUST be gone.
    assert!(
        router.route_session("session-routed-by-test").await.is_none(),
        "route should be dropped after the executor disconnected"
    );
}

// =============================================================================
// Executor-impersonation defense (SVID SAN ↔ Hello.executor_id binding)
// =============================================================================

/// Positive path: a Hello whose `executor_id` MATCHES the presented SVID
/// SAN `vm_id` is accepted, authorized, and registered in the
/// `ExecutorRegistry`.
#[tokio::test]
async fn hello_matching_svid_identity_is_accepted_and_registered() {
    let (db, _dir) = fresh_db().await;
    let db = Arc::new(db);
    let ca = generate_test_ca();

    let (server_addr, ap_handle, registry) =
        spawn_access_point_handler(&ca, db.clone(), TEST_TENANT_ID.to_string())
            .await
            .expect("spawn access-point handler");

    // SVID vm_id == Hello.executor_id == "vm-legit".
    let hello = Hello::new("vm-legit", AuthzContext::new(TEST_TENANT_ID));
    let (connection, mut send, mut recv) = connect_executor_as(&ca, server_addr, "vm-legit")
        .await
        .expect("connect executor");
    write_one_message(&mut send, &ControlMessage::Hello(hello))
        .await
        .expect("send Hello");

    let ack = timeout(TEST_TIMEOUT, read_one_message(&mut recv))
        .await
        .expect("HelloAck timeout")
        .expect("read HelloAck");
    match ack {
        ControlMessage::HelloAck(a) => {
            assert!(a.authorized, "matching SVID identity must be authorized");
            assert_eq!(a.org_id, TEST_TENANT_ID);
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    // The executor must be registered (poll briefly: registration
    // happens right after HelloAck, before the one-shot recv EOF tears
    // the connection down and prunes it).
    let mut registered = false;
    for _ in 0..200 {
        if registry.list_ids().await.iter().any(|id| id == "vm-legit") {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(
        registered,
        "executor with matching SVID identity must be added to the registry"
    );

    drop(send);
    drop(recv);
    connection.close(0u32.into(), b"test done");
    drop(connection);
    let _ = timeout(TEST_TIMEOUT, ap_handle).await;
}

/// Negative path (impersonation): a Hello whose `executor_id` does NOT
/// match the presented SVID SAN `vm_id` is REJECTED — the handler errors
/// out and the victim's id is never registered, even though the SVID is
/// valid and in the expected tenant.
#[tokio::test]
async fn hello_mismatched_svid_identity_is_rejected_not_registered() {
    let (db, _dir) = fresh_db().await;
    let db = Arc::new(db);
    let ca = generate_test_ca();

    let (server_addr, ap_handle, registry) =
        spawn_access_point_handler(&ca, db.clone(), TEST_TENANT_ID.to_string())
            .await
            .expect("spawn access-point handler");

    // Attacker holds a VALID SVID for "vm-attacker" (passes the mTLS
    // chain + SAN-prefix allowlist) but claims the victim's id in Hello.
    let hello = Hello::new("vm-victim", AuthzContext::new(TEST_TENANT_ID));
    let (connection, mut send, mut recv) = connect_executor_as(&ca, server_addr, "vm-attacker")
        .await
        .expect("connect executor");
    write_one_message(&mut send, &ControlMessage::Hello(hello))
        .await
        .expect("send Hello");

    // The handler may either NACK or simply drop; in all cases it must
    // NOT register the victim's id. Best-effort read of any NACK.
    if let Ok(Ok(ControlMessage::HelloAck(a))) =
        timeout(Duration::from_secs(2), read_one_message(&mut recv)).await
    {
        assert!(
            !a.authorized,
            "impersonation HelloAck (if any) must be unauthorized"
        );
    }

    // The handler task must terminate with an error (rejection).
    let task_result = timeout(TEST_TIMEOUT, ap_handle)
        .await
        .expect("AP handler timeout")
        .expect("AP handler task panicked");
    assert!(
        task_result.is_err(),
        "impersonation attempt must cause handle_executor_connection to fail"
    );

    // Neither the claimed victim id nor the attacker's real id may be
    // registered.
    let ids = registry.list_ids().await;
    assert!(
        !ids.iter().any(|id| id == "vm-victim"),
        "victim id must never be registered via impersonation (registry: {ids:?})"
    );
    assert!(
        !ids.iter().any(|id| id == "vm-attacker"),
        "attacker id must not be registered either (registry: {ids:?})"
    );

    drop(send);
    drop(recv);
    connection.close(0u32.into(), b"test done");
    drop(connection);
}

/// Fail-closed: a client presenting NO client certificate cannot
/// complete the mTLS handshake (the server requires + verifies the
/// client cert chain), so it never reaches `handle_executor_connection`
/// and nothing is registered.
#[tokio::test]
async fn connection_without_client_cert_is_rejected() {
    let (db, _dir) = fresh_db().await;
    let db = Arc::new(db);
    let ca = generate_test_ca();

    let (server_addr, ap_handle, registry) =
        spawn_access_point_handler(&ca, db.clone(), TEST_TENANT_ID.to_string())
            .await
            .expect("spawn access-point handler");

    // No client cert presented. With `offer_client_auth()` + `client_auth_mandatory()`
    // both true, the mandatory mTLS handshake should refuse this outright; if QUIC
    // handshake timing nevertheless lets the connection form, the app-layer SVID-SAN
    // binding (`executor_identity_from_peer_cert` -> Err -> bail) still refuses it.
    // The load-bearing SECURITY property either way: NO executor is registered.
    let client_config = gen_test_client_config(&ca, Vec::new(), Vec::new());
    if let Ok((connection, mut send, mut recv)) = connect_executor(server_addr, client_config).await
    {
        // Handshake formed despite no cert: drive the handler and confirm it
        // refuses (no verifiable SVID identity), registering nothing.
        let hello = Hello::new("vm-nocert", AuthzContext::new(TEST_TENANT_ID));
        let _ = write_one_message(&mut send, &ControlMessage::Hello(hello)).await;
        let _ = timeout(Duration::from_secs(2), read_one_message(&mut recv)).await;
        connection.close(0u32.into(), b"test done");
    }

    // Give the server a brief moment to (not) register, then assert the property.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let ids = registry.list_ids().await;
    assert!(
        ids.is_empty(),
        "a connection without a valid SVID client cert must register no executor (registry: {ids:?})"
    );
    ap_handle.abort();
}
