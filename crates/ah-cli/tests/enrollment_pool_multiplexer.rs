// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 verification tests — per-enrollment QUIC connection pool /
//! multiplexer in `ah server enrollment-agent`.
//!
//! The four tests below cover the verification block in
//! `milestones/Executor-Enrollment.plan.org §M10`:
//!
//! 1. `pool_spins_up_one_connection_per_enrollment`
//! 2. `pool_isolates_disconnect_to_one_enrollment`
//! 3. `routing_directs_records_to_named_enrollment`
//! 4. `pool_hot_reload_diff_minimizes_churn`
//!
//! Each test spins up one or more in-process QUIC "mock access-point"
//! servers (same `rustls + rcgen` pattern as
//! `access_point_spiffe_tests.rs::e2e_mutual_spiffe_auth`) and wires
//! the enrollment-pool's connector against pre-issued SVIDs so we can
//! verify per-enrollment SVID isolation without bringing up the
//! production bootstrap pickup flow.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use quinn::{Connection, Endpoint};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tempfile::tempdir;
use tokio::sync::Mutex;
use tokio::time::{Instant as TokioInstant, sleep, timeout};
use x509_parser::prelude::*;

use ah_cli::server::enrollment_ipc::{self, RoutedRequest, RoutedResponse};
use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, IpcRouter, PoolConfig, RouteOutcome,
    RuntimeState,
};
use ah_connectivity::install_default_crypto_provider;
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentState};

// =============================================================================
// Mock access-point QUIC server
// =============================================================================

/// One mock access-point server. Accepts mTLS QUIC connections from
/// the pool's per-enrollment task, records every uni-stream "heartbeat"
/// the task writes (counted via `heartbeat_count`), and exposes the
/// running endpoint so tests can close it to simulate a server crash.
struct MockAccessPoint {
    endpoint: Endpoint,
    addr: SocketAddr,
    heartbeat_count: Arc<AtomicU64>,
    /// Captured SVID DER from the first connection accepted on this
    /// server. Tests inspect the serial number to assert
    /// per-enrollment SVID isolation.
    first_client_cert_der: Arc<Mutex<Option<Vec<u8>>>>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl MockAccessPoint {
    async fn spawn(ca: &TestCa) -> Result<Self> {
        let server_spiffe_id = "spiffe://example.org/ah/access-point";
        let (server_cert_der, server_key_der) =
            issue_spiffe_leaf(ca, server_spiffe_id, &["localhost"], false)?;

        let mut ca_roots = RootCertStore::empty();
        ca_roots.add(CertificateDer::from(ca.cert.der().to_vec()))?;

        let server_chain = vec![CertificateDer::from(server_cert_der)];
        let server_key = PrivateKeyDer::try_from(server_key_der)
            .map_err(|e| anyhow::anyhow!("server key DER: {e}"))?;

        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(ca_roots))
            .build()
            .context("build client cert verifier")?;
        let mut crypto = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(server_chain, server_key)
            .context("server tls config")?;
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];

        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
            .context("quic server config")?;
        let server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));

        let endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
            .context("bind QUIC server")?;
        let addr = endpoint.local_addr().context("server addr")?;

        let heartbeat_count = Arc::new(AtomicU64::new(0));
        let first_client_cert_der = Arc::new(Mutex::new(None));

        let endpoint_clone = endpoint.clone();
        let hb_counter = heartbeat_count.clone();
        let first_client = first_client_cert_der.clone();

        let accept_task = tokio::spawn(async move {
            while let Some(connecting) = endpoint_clone.accept().await {
                let hb_counter = hb_counter.clone();
                let first_client = first_client.clone();
                tokio::spawn(async move {
                    let conn = match connecting.await {
                        Ok(c) => c,
                        Err(_) => return,
                    };

                    // Capture the client SVID on the first accept so
                    // tests can assert per-enrollment isolation.
                    // Copy the cert bytes out and drop the
                    // `peer_identity` box BEFORE awaiting (it's `dyn
                    // Any` which is `!Send`, so it can't cross
                    // `.await`).
                    let captured_cert: Option<Vec<u8>> = (|| {
                        let identity = conn.peer_identity()?;
                        let certs = identity.downcast_ref::<Vec<CertificateDer<'static>>>()?;
                        Some(certs.first()?.as_ref().to_vec())
                    })();
                    if let Some(cert_bytes) = captured_cert {
                        let mut slot = first_client.lock().await;
                        if slot.is_none() {
                            *slot = Some(cert_bytes);
                        }
                    }

                    // SC3: the pool opens a bidi control stream and
                    // sends a `ControlMessage::Hello`, then blocks on a
                    // `HelloAck` before it enters the heartbeat loop.
                    // Answer it the same way the production access point
                    // does so the per-enrollment task progresses past
                    // the handshake; otherwise no uni heartbeats ever
                    // flow. Run the bidi handshake on a sibling task so
                    // the uni drain loop below can run concurrently.
                    let hello_conn = conn.clone();
                    tokio::spawn(async move {
                        answer_hello(&hello_conn).await;
                    });

                    // Drain incoming uni streams; each one is a
                    // heartbeat marker from the pool.
                    loop {
                        match conn.accept_uni().await {
                            Ok(mut recv) => {
                                // The pool writes a single tiny marker
                                // (`b"hb"`); cap at 4 bytes so a
                                // misbehaving peer can't blow memory.
                                if recv.read_to_end(16).await.is_ok() {
                                    hb_counter.fetch_add(1, Ordering::SeqCst);
                                }
                            }
                            Err(_) => return,
                        }
                    }
                });
            }
        });

        Ok(Self {
            endpoint,
            addr,
            heartbeat_count,
            first_client_cert_der,
            accept_task,
        })
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn heartbeats(&self) -> u64 {
        self.heartbeat_count.load(Ordering::SeqCst)
    }

    async fn first_client_cert_der(&self) -> Option<Vec<u8>> {
        self.first_client_cert_der.lock().await.clone()
    }

    async fn shutdown(self) {
        self.endpoint.close(0u32.into(), b"test shutdown");
        let _ = self.endpoint.wait_idle().await;
        self.accept_task.abort();
    }
}

/// Accept the executor's SC3 bidi control stream, read its
/// `ControlMessage::Hello`, and reply with an authorizing `HelloAck` —
/// the minimal subset of the production access point's
/// `handle_executor_connection` handshake. The pool's
/// `send_hello_and_await_ack` blocks on this ack before it starts
/// heartbeating, so without it the mock would never see any uni
/// heartbeats.
async fn answer_hello(conn: &Connection) {
    use ah_connectivity::control_messages::{ControlMessage, HelloAck};

    let (mut send, mut recv) = match conn.accept_bi().await {
        Ok(pair) => pair,
        Err(_) => return,
    };

    // Read the Hello until the executor finishes its send half (EOF).
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut org_id = String::new();
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(0)) | Ok(None) => break,
            Ok(Some(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 1024 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    if let Ok(ControlMessage::Hello(hello)) = serde_json::from_slice::<ControlMessage>(&buf) {
        org_id = hello.authz_context.org_id.clone();
    }

    let ack = HelloAck {
        org_id,
        authorized: true,
        message: Some("mock access point: welcome".to_string()),
        authorized_at: chrono::Utc::now(),
    };
    if let Ok(bytes) = serde_json::to_vec(&ControlMessage::HelloAck(ack)) {
        let _ = send.write_all(&bytes).await;
        let _ = send.finish();
    }
}

// =============================================================================
// rcgen CA + leaf helpers (cloned from access_point_spiffe_tests.rs because
// that module is file-private; refactoring it into a shared `test_support`
// crate is a separate cleanup task and would risk regressing the dozens of
// SPIFFE tests that already depend on it).
// =============================================================================

struct TestCa {
    cert: Arc<Certificate>,
    key: Arc<KeyPair>,
}

fn generate_test_ca() -> TestCa {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "M10 Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let key = KeyPair::generate().expect("ca key");
    let cert = params.self_signed(&key).expect("self-sign ca");
    TestCa {
        cert: Arc::new(cert),
        key: Arc::new(key),
    }
}

fn issue_spiffe_leaf(
    ca: &TestCa,
    spiffe_id: &str,
    dns_names: &[&str],
    client: bool,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut params =
        CertificateParams::new(dns_names.iter().map(|d| d.to_string()).collect::<Vec<_>>())?;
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
    params.subject_alt_names.push(SanType::URI(spiffe_id.to_string().try_into()?));
    let leaf_key = KeyPair::generate()?;
    let cert = params.signed_by(&leaf_key, &ca.cert, &ca.key)?;
    Ok((cert.der().to_vec(), leaf_key.serialize_der()))
}

fn extract_cert_serial_hex(cert_der: &[u8]) -> String {
    let (_, cert) = X509Certificate::from_der(cert_der).expect("parse cert");
    cert.serial
        .to_bytes_be()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>()
}

// =============================================================================
// In-process connector that the pool drives
// =============================================================================

/// One pre-issued SVID per enrollment, plus the target address. The
/// test connector looks the entry up by name when the pool calls
/// `connect`.
#[derive(Clone)]
struct TestSvidBlob {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    target: SocketAddr,
}

/// Test connector. The pool holds an `Arc<dyn Connector>`; this
/// implementation looks up the SVID + endpoint for each enrollment by
/// name and opens a real QUIC connection against the mock access
/// point. Failures (no entry for that name) bubble up as errors so
/// the pool's normal reconnect-with-backoff path engages, exactly as
/// it would in production.
struct TestConnector {
    ca_roots: RootCertStore,
    blobs: Arc<Mutex<HashMap<String, TestSvidBlob>>>,
}

impl TestConnector {
    fn new(ca_cert_der: Vec<u8>) -> Self {
        let mut ca_roots = RootCertStore::empty();
        ca_roots
            .add(CertificateDer::from(ca_cert_der))
            .expect("add ca to test connector roots");
        Self {
            ca_roots,
            blobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn insert(&self, name: &str, blob: TestSvidBlob) {
        self.blobs.lock().await.insert(name.to_string(), blob);
    }

    async fn remove(&self, name: &str) {
        self.blobs.lock().await.remove(name);
    }
}

#[async_trait]
impl Connector for TestConnector {
    async fn connect(&self, entry: &EnrollmentEntry) -> anyhow::Result<Connection> {
        let blob = {
            let guard = self.blobs.lock().await;
            guard.get(&entry.name).cloned()
        };
        let blob = match blob {
            Some(b) => b,
            None => anyhow::bail!(
                "test connector has no SVID blob registered for enrollment '{}'",
                entry.name
            ),
        };

        let chain = vec![CertificateDer::from(blob.cert_der)];
        let key = PrivateKeyDer::try_from(blob.key_der)
            .map_err(|e| anyhow::anyhow!("client key DER: {e}"))?;

        let mut tls = rustls::ClientConfig::builder()
            .with_root_certificates(self.ca_roots.clone())
            .with_client_auth_cert(chain, key)
            .map_err(|e| anyhow::anyhow!("client TLS config: {e}"))?;
        tls.alpn_protocols = vec![b"hq-29".to_vec()];
        let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
            .map_err(|e| anyhow::anyhow!("quic client config: {e}"))?;
        let client_config = quinn::ClientConfig::new(Arc::new(quic));

        // Bind a fresh client socket per connection — production
        // shares one endpoint across enrollments, but for tests the
        // isolation is more important than the syscall savings.
        let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap())
            .map_err(|e| anyhow::anyhow!("bind client endpoint: {e}"))?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(blob.target, "localhost")
            .map_err(|e| anyhow::anyhow!("connect initiation: {e}"))?;
        let conn = connecting.await.map_err(|e| anyhow::anyhow!("handshake: {e}"))?;

        // The pool keeps `conn`; the endpoint must outlive it too,
        // so we leak it here. Tests run for at most a few seconds so
        // this is fine. (Production owns the endpoint outside the
        // connector and reuses it for every reconnect.)
        Box::leak(Box::new(endpoint));

        Ok(conn)
    }
}

// =============================================================================
// Helpers shared across the four tests
// =============================================================================

fn entry(name: &str, remote: &str) -> EnrollmentEntry {
    EnrollmentEntry {
        name: name.to_string(),
        remote_server: remote.to_string(),
        fleet_url: None,
        identity_provider: ah_enroll_config::IdentityProviderKind::Files,
        identity_spiffe_socket: None,
        identity_cert: None,
        identity_key: None,
        identity_vault_addr: None,
        identity_vault_mount: None,
        identity_vault_role: None,
        identity_vault_token: None,
        identity_exec_command: None,
        bootstrap_source: None,
        state: EnrollmentState::Active,
        // These fixtures stand in for rows a human enrolled (§2.3); the
        // daemon-owned `auto` provenance (§2.4.4) is exercised in
        // `ah-enroll-config`'s registry round-trip test.
        source: ah_enroll_config::EnrollmentSource::Operator,
        last_error: None,
        operations_config: None,
    }
}

fn registry_with(entries: Vec<EnrollmentEntry>, default: Option<&str>) -> EnrollmentRegistry {
    EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: default.map(|s| s.to_string()),
        enrollments: entries,
    }
}

/// Poll until `pred` returns true or `deadline` elapses. Returns
/// `true` on success.
async fn wait_until<F, Fut>(deadline: Duration, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = TokioInstant::now();
    while start.elapsed() < deadline {
        if pred().await {
            return true;
        }
        sleep(Duration::from_millis(25)).await;
    }
    pred().await
}

/// How long a test waits for an enrollment's first `Hello`/`HelloAck` to
/// complete (observed as heartbeats reaching the mock).
///
/// `Available` is published as soon as the QUIC connection is up, but the
/// first `Hello` of a process waits for the executor-feature probes
/// (`FeatureAdvertiser::for_hello`, Self-Hosted-Fleet M4), which run real
/// probes bounded by their own timeouts (the network-egress probe alone
/// allows 3 s). On a loaded host that alone outlasts a 5 s window, and while
/// the probes run the task does not watch the connection. Tests therefore
/// wait for the handshake itself, generously, before asserting anything
/// that depends on it.
const FIRST_HELLO_DEADLINE: Duration = Duration::from_secs(60);

fn pool_config(connector: Arc<dyn Connector>) -> PoolConfig {
    PoolConfig::new(connector)
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests())
}

// =============================================================================
// Test 1: pool_spins_up_one_connection_per_enrollment
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn pool_spins_up_one_connection_per_enrollment() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server_a = MockAccessPoint::spawn(&ca).await?;
    let server_b = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    // Pre-issue one SVID per enrollment. The whole point of the M10
    // pool is that the two SVIDs are independent — they share a CA
    // but live in separate `ConnectionContext`s, so when the access
    // point inspects the peer cert it sees a distinct SerialNumber
    // for each enrollment.
    let (alpha_cert, alpha_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/alpha", &[], true)?;
    let (beta_cert, beta_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/beta", &[], true)?;
    let alpha_serial = extract_cert_serial_hex(&alpha_cert);
    let beta_serial = extract_cert_serial_hex(&beta_cert);
    assert_ne!(
        alpha_serial, beta_serial,
        "rcgen should generate distinct serials for each leaf"
    );

    connector
        .insert(
            "alpha",
            TestSvidBlob {
                cert_der: alpha_cert,
                key_der: alpha_key,
                target: server_a.addr(),
            },
        )
        .await;
    connector
        .insert(
            "beta",
            TestSvidBlob {
                cert_der: beta_cert,
                key_der: beta_key,
                target: server_b.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(
        vec![
            entry("alpha", &format!("https://{}", server_a.addr())),
            entry("beta", &format!("https://{}", server_b.addr())),
        ],
        Some("alpha"),
    );
    pool.start(&registry).await;

    // Wait for both tasks to reach `Available` (QUIC connection up).
    let handles_map = pool.handles();
    let reached_available = wait_until(Duration::from_secs(5), || {
        let map = handles_map.clone();
        async move {
            let map = map.read().await;
            if map.len() != 2 {
                return false;
            }
            for handle in map.values() {
                let st = handle.current_status().await;
                if !matches!(st.state, RuntimeState::Available) {
                    return false;
                }
            }
            true
        }
    })
    .await;
    assert!(
        reached_available,
        "both enrollments should reach Available within 5s"
    );

    // Wait for at least 2 heartbeats on each side so the test asserts
    // an *advancing* counter, not just a startup blip. The first ones only
    // flow once the first `Hello` completes (see `FIRST_HELLO_DEADLINE`).
    let advanced = wait_until(FIRST_HELLO_DEADLINE, || async {
        server_a.heartbeats() >= 2 && server_b.heartbeats() >= 2
    })
    .await;
    assert!(
        advanced,
        "both servers should record >= 2 heartbeats within {FIRST_HELLO_DEADLINE:?}; got a={} b={}",
        server_a.heartbeats(),
        server_b.heartbeats()
    );

    // (1) Both servers received a connection (the Hello-equivalent
    // for our mock is a successful client-cert handshake).
    let alpha_observed = server_a.first_client_cert_der().await.context("alpha cert")?;
    let beta_observed = server_b.first_client_cert_der().await.context("beta cert")?;

    // (2) Per-enrollment SVID isolation: distinct serials per server.
    let alpha_observed_serial = extract_cert_serial_hex(&alpha_observed);
    let beta_observed_serial = extract_cert_serial_hex(&beta_observed);
    assert_eq!(
        alpha_observed_serial, alpha_serial,
        "server A should see alpha's SVID serial"
    );
    assert_eq!(
        beta_observed_serial, beta_serial,
        "server B should see beta's SVID serial"
    );
    assert_ne!(
        alpha_observed_serial, beta_observed_serial,
        "the two enrollments must present distinct X.509 SerialNumbers"
    );

    // (3) Heartbeat counters on both server sides advance
    // independently.
    let a_before = server_a.heartbeats();
    let b_before = server_b.heartbeats();
    sleep(Duration::from_millis(200)).await;
    assert!(
        server_a.heartbeats() > a_before,
        "alpha heartbeat counter should keep advancing"
    );
    assert!(
        server_b.heartbeats() > b_before,
        "beta heartbeat counter should keep advancing"
    );

    pool.shutdown().await;
    server_a.shutdown().await;
    server_b.shutdown().await;
    Ok(())
}

// =============================================================================
// Test 2: pool_isolates_disconnect_to_one_enrollment
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn pool_isolates_disconnect_to_one_enrollment() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server_a = MockAccessPoint::spawn(&ca).await?;
    let server_b = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (alpha_cert, alpha_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/alpha", &[], true)?;
    let (beta_cert, beta_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/beta", &[], true)?;

    connector
        .insert(
            "alpha",
            TestSvidBlob {
                cert_der: alpha_cert,
                key_der: alpha_key,
                target: server_a.addr(),
            },
        )
        .await;
    connector
        .insert(
            "beta",
            TestSvidBlob {
                cert_der: beta_cert,
                key_der: beta_key,
                target: server_b.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(
        vec![
            entry("alpha", &format!("https://{}", server_a.addr())),
            entry("beta", &format!("https://{}", server_b.addr())),
        ],
        Some("alpha"),
    );
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                for handle in map.values() {
                    let st = handle.current_status().await;
                    if !matches!(st.state, RuntimeState::Available) {
                        return false;
                    }
                }
                map.len() == 2
            }
        })
        .await,
        "both enrollments should reach Available before we kill server A"
    );
    // `Available` only means the QUIC connection is up. Kill server A only
    // once both handshakes completed, or alpha's task may still be running
    // its first-`Hello` feature probes and not yet watching the connection
    // (see `FIRST_HELLO_DEADLINE`).
    assert!(
        wait_until(FIRST_HELLO_DEADLINE, || async {
            server_a.heartbeats() >= 1 && server_b.heartbeats() >= 1
        })
        .await,
        "both enrollments should complete their Hello and heartbeat before we kill \
         server A; got a={} b={}",
        server_a.heartbeats(),
        server_b.heartbeats()
    );

    // Capture beta's baseline heartbeat count.
    let beta_baseline = server_b.heartbeats();

    // Kill server A → enrollment alpha will see its connection drop.
    server_a.shutdown().await;

    // Alpha should leave Available within a couple of beats. We
    // accept either Degraded or Lost — the spec calls for the task
    // to enter the reconnect loop; the precise enum is implementation
    // detail.
    let alpha_handle = {
        let map = handles_map.read().await;
        map.get("alpha").cloned().context("alpha handle present")?
    };
    let alpha_degraded = wait_until(Duration::from_secs(3), || {
        let h = alpha_handle.clone();
        async move {
            let st = h.current_status().await;
            !matches!(st.state, RuntimeState::Available)
        }
    })
    .await;
    assert!(
        alpha_degraded,
        "alpha should leave Available state after server A dies; current state: {:?}",
        alpha_handle.current_status().await
    );

    // Beta keeps heartbeating: its counter must advance past the
    // baseline within the same window.
    let beta_kept_going = wait_until(Duration::from_secs(3), || async {
        server_b.heartbeats() > beta_baseline + 1
    })
    .await;
    assert!(
        beta_kept_going,
        "beta should keep heartbeating after server A dies; saw {} (baseline {})",
        server_b.heartbeats(),
        beta_baseline
    );

    // Status surface is asymmetric: alpha is not-Available, beta is
    // Available.
    let beta_handle = {
        let map = handles_map.read().await;
        map.get("beta").cloned().context("beta handle present")?
    };
    let beta_status = beta_handle.current_status().await;
    let alpha_status = alpha_handle.current_status().await;
    assert!(
        matches!(beta_status.state, RuntimeState::Available),
        "beta must remain Available; got {:?}",
        beta_status.state
    );
    assert!(
        !matches!(alpha_status.state, RuntimeState::Available),
        "alpha must NOT be Available; got {:?}",
        alpha_status.state
    );

    pool.shutdown().await;
    server_b.shutdown().await;
    Ok(())
}

// =============================================================================
// Test 3: routing_directs_records_to_named_enrollment
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn routing_directs_records_to_named_enrollment() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server_a = MockAccessPoint::spawn(&ca).await?;
    let server_b = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (alpha_cert, alpha_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/alpha", &[], true)?;
    let (beta_cert, beta_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/beta", &[], true)?;

    connector
        .insert(
            "alpha",
            TestSvidBlob {
                cert_der: alpha_cert,
                key_der: alpha_key,
                target: server_a.addr(),
            },
        )
        .await;
    connector
        .insert(
            "beta",
            TestSvidBlob {
                cert_der: beta_cert,
                key_der: beta_key,
                target: server_b.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(
        vec![
            entry("alpha", &format!("https://{}", server_a.addr())),
            entry("beta", &format!("https://{}", server_b.addr())),
        ],
        Some("alpha"),
    );
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                for handle in map.values() {
                    let st = handle.current_status().await;
                    if !matches!(st.state, RuntimeState::Available) {
                        return false;
                    }
                }
                map.len() == 2
            }
        })
        .await,
        "both enrollments should reach Available"
    );

    // Bring up the IPC router socket so the test exercises the same
    // length-prefixed wire format the production daemon serves.
    let dir = tempdir().context("tempdir")?;
    let socket_path = dir.path().join("router.sock");
    let listener = enrollment_ipc::bind_router_socket(&socket_path)?;
    let router = Arc::new(IpcRouter::new(pool.handles(), pool.default_slot()));
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let router_shutdown = shutdown.clone();
    let router_handle = tokio::spawn(async move {
        enrollment_ipc::serve(listener, router, router_shutdown).await;
    });

    // Request 1: explicit X-AH-Enrollment: alpha. Should reach
    // server A's handle.
    let req = RoutedRequest {
        enrollment: Some("alpha".to_string()),
        frame_count: 3,
    };
    let resp = enrollment_ipc::send_request(&socket_path, &req).await?;
    match resp {
        RoutedResponse::Routed {
            enrollment,
            accepted,
        } => {
            assert_eq!(enrollment, "alpha");
            assert_eq!(accepted, 3);
        }
        other => panic!("expected Routed{{alpha,3}}, got {other:?}"),
    }

    // Request 2: explicit beta.
    let req = RoutedRequest {
        enrollment: Some("beta".to_string()),
        frame_count: 5,
    };
    let resp = enrollment_ipc::send_request(&socket_path, &req).await?;
    match resp {
        RoutedResponse::Routed {
            enrollment,
            accepted,
        } => {
            assert_eq!(enrollment, "beta");
            assert_eq!(accepted, 5);
        }
        other => panic!("expected Routed{{beta,5}}, got {other:?}"),
    }

    // Request 3: no header → default (alpha).
    let req = RoutedRequest {
        enrollment: None,
        frame_count: 1,
    };
    let resp = enrollment_ipc::send_request(&socket_path, &req).await?;
    match resp {
        RoutedResponse::Routed {
            enrollment,
            accepted,
        } => {
            assert_eq!(
                enrollment, "alpha",
                "no header → should fall back to default (alpha)"
            );
            assert_eq!(accepted, 1);
        }
        other => panic!("expected Routed{{alpha,1}} (default fallback), got {other:?}"),
    }

    // Request 4: wrong enrollment name → Unknown / 4xx-equivalent.
    let req = RoutedRequest {
        enrollment: Some("ghost".to_string()),
        frame_count: 9,
    };
    let resp = enrollment_ipc::send_request(&socket_path, &req).await?;
    match resp {
        RoutedResponse::Unknown { enrollment, .. } => assert_eq!(enrollment, "ghost"),
        other => panic!("expected Unknown{{ghost}}, got {other:?}"),
    }

    // Cross-check: the router resolved alpha → server-A-bound handle
    // and beta → server-B-bound handle. We assert by looking at the
    // stable_id stored in each handle and verifying it differs (one
    // QUIC connection apiece, no cross-routing).
    let alpha_stable_id = handles_map
        .read()
        .await
        .get("alpha")
        .context("alpha")?
        .current_status()
        .await
        .stable_id;
    let beta_stable_id = handles_map
        .read()
        .await
        .get("beta")
        .context("beta")?
        .current_status()
        .await
        .stable_id;
    assert!(alpha_stable_id.is_some() && beta_stable_id.is_some());
    assert_ne!(
        alpha_stable_id, beta_stable_id,
        "alpha and beta must have distinct QUIC connections"
    );

    // Also exercise the in-process router directly (without going
    // over the socket) so we verify the same path the daemon uses
    // internally — the spec's "M10 demonstrates routing decision".
    let router_direct = IpcRouter::new(pool.handles(), pool.default_slot());
    match router_direct.route(Some("alpha")).await {
        RouteOutcome::Routed { enrollment, handle } => {
            assert_eq!(enrollment, "alpha");
            assert_eq!(handle.current_status().await.stable_id, alpha_stable_id);
        }
        other => panic!("expected Routed for alpha, got {other:?}"),
    }
    match router_direct.route(None).await {
        RouteOutcome::Routed { enrollment, .. } => {
            assert_eq!(enrollment, "alpha", "default fallback must select alpha");
        }
        other => panic!("expected default routed to alpha, got {other:?}"),
    }

    shutdown.notify_waiters();
    // Connect once more to wake the accept loop out of `accept().await`.
    let _ = tokio::net::UnixStream::connect(&socket_path).await;
    let _ = timeout(Duration::from_secs(2), router_handle).await;

    pool.shutdown().await;
    server_a.shutdown().await;
    server_b.shutdown().await;
    Ok(())
}

// =============================================================================
// Test 4: pool_hot_reload_diff_minimizes_churn
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn pool_hot_reload_diff_minimizes_churn() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server_a = MockAccessPoint::spawn(&ca).await?;
    let server_b = MockAccessPoint::spawn(&ca).await?;
    let server_c = MockAccessPoint::spawn(&ca).await?;
    let server_d = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (alpha_cert, alpha_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/alpha", &[], true)?;
    let (beta_cert, beta_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/beta", &[], true)?;
    let (gamma_cert, gamma_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/gamma", &[], true)?;
    let (delta_cert, delta_key) =
        issue_spiffe_leaf(&ca, "spiffe://example.org/ah/executor/delta", &[], true)?;

    connector
        .insert(
            "alpha",
            TestSvidBlob {
                cert_der: alpha_cert,
                key_der: alpha_key,
                target: server_a.addr(),
            },
        )
        .await;
    connector
        .insert(
            "beta",
            TestSvidBlob {
                cert_der: beta_cert,
                key_der: beta_key,
                target: server_b.addr(),
            },
        )
        .await;
    connector
        .insert(
            "gamma",
            TestSvidBlob {
                cert_der: gamma_cert,
                key_der: gamma_key,
                target: server_c.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let initial_registry = registry_with(
        vec![
            entry("alpha", &format!("https://{}", server_a.addr())),
            entry("beta", &format!("https://{}", server_b.addr())),
            entry("gamma", &format!("https://{}", server_c.addr())),
        ],
        Some("alpha"),
    );
    pool.start(&initial_registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                if map.len() != 3 {
                    return false;
                }
                for handle in map.values() {
                    let st = handle.current_status().await;
                    if !matches!(st.state, RuntimeState::Available) {
                        return false;
                    }
                }
                true
            }
        })
        .await,
        "all three initial enrollments should reach Available"
    );

    // Capture the stable_id for alpha and gamma BEFORE the reload.
    let alpha_id_before = handles_map
        .read()
        .await
        .get("alpha")
        .context("alpha pre-reload")?
        .current_status()
        .await
        .stable_id
        .context("alpha pre-reload stable_id")?;
    let gamma_id_before = handles_map
        .read()
        .await
        .get("gamma")
        .context("gamma pre-reload")?
        .current_status()
        .await
        .stable_id
        .context("gamma pre-reload stable_id")?;

    // Now reload: drop beta, add delta, leave alpha and gamma
    // untouched.
    connector.remove("beta").await;
    connector
        .insert(
            "delta",
            TestSvidBlob {
                cert_der: delta_cert,
                key_der: delta_key,
                target: server_d.addr(),
            },
        )
        .await;
    let next_registry = registry_with(
        vec![
            entry("alpha", &format!("https://{}", server_a.addr())),
            entry("gamma", &format!("https://{}", server_c.addr())),
            entry("delta", &format!("https://{}", server_d.addr())),
        ],
        Some("alpha"),
    );
    let (added, removed, updated) = pool.reload(&next_registry).await;

    // The diff itself should be precisely (added=[delta],
    // removed=[beta], updated=[]).
    let mut added_sorted = added.clone();
    added_sorted.sort();
    let mut removed_sorted = removed.clone();
    removed_sorted.sort();
    assert_eq!(added_sorted, vec!["delta".to_string()], "added");
    assert_eq!(removed_sorted, vec!["beta".to_string()], "removed");
    assert!(
        updated.is_empty(),
        "alpha + gamma must not appear in `updated`; got {updated:?}"
    );

    // alpha and gamma's connections must keep their stable_id (no
    // teardown).
    let alpha_id_after = handles_map
        .read()
        .await
        .get("alpha")
        .context("alpha post-reload")?
        .current_status()
        .await
        .stable_id
        .context("alpha post-reload stable_id")?;
    let gamma_id_after = handles_map
        .read()
        .await
        .get("gamma")
        .context("gamma post-reload")?
        .current_status()
        .await
        .stable_id
        .context("gamma post-reload stable_id")?;
    assert_eq!(
        alpha_id_before, alpha_id_after,
        "alpha's QUIC connection must not be reconnected"
    );
    assert_eq!(
        gamma_id_before, gamma_id_after,
        "gamma's QUIC connection must not be reconnected"
    );

    // beta should be gone from the handle map.
    assert!(
        handles_map.read().await.get("beta").is_none(),
        "beta must be removed from the handle map after reload"
    );

    // delta should be present and reach Available.
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                if let Some(handle) = map.get("delta") {
                    let st = handle.current_status().await;
                    matches!(st.state, RuntimeState::Available) && st.stable_id.is_some()
                } else {
                    false
                }
            }
        })
        .await,
        "delta must come up post-reload"
    );

    pool.shutdown().await;
    server_a.shutdown().await;
    server_b.shutdown().await;
    server_c.shutdown().await;
    server_d.shutdown().await;
    Ok(())
}
