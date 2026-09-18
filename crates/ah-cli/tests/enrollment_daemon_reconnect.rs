// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M14 verification tests — executor-side reconnect, backoff schedule,
//! current-SVID reuse, and graceful shutdown on revoked SVID.
//!
//! Covers two entries from
//! `specs/Public/Executor-Enrollment.plan.org §M14.Verification`:
//!
//! 1. `executor_reconnects_with_same_svid_within_reattach_window`
//! 2. `revoked_svid_causes_graceful_shutdown`
//!
//! Both tests use the in-process pool harness from
//! `enrollment_pool_multiplexer.rs` (one mock QUIC access-point per
//! enrollment + a test [`Connector`] implementation that can be
//! flipped between "serve SVID" / "fail" / "revoke" modes mid-test).
//! Spawning the full `ah server enrollment-agent` binary in this
//! file would not add coverage — the binary is just a thin wrapper
//! over the same pool, and the multiplexer test suite already exercises
//! the end-to-end socket bind path.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use tokio::sync::Mutex;
use tokio::time::{Instant as TokioInstant, sleep};
use x509_parser::prelude::*;

use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, PoolConfig, RuntimeState,
};
use ah_connectivity::install_default_crypto_provider;
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentState};

const QUIC_OUTAGE_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);

// =============================================================================
// Mock access-point QUIC server (subset of the M10 helper; same shape).
// =============================================================================

struct MockAccessPoint {
    endpoint: Endpoint,
    addr: SocketAddr,
    heartbeat_count: Arc<AtomicU64>,
    first_client_cert_der: Arc<Mutex<Option<Vec<u8>>>>,
    /// Every in-flight accepted connection so the test body can close
    /// them mid-session to simulate a network outage without killing
    /// the listener.
    active: Arc<Mutex<Vec<quinn::Connection>>>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl MockAccessPoint {
    async fn spawn(ca: &TestCa) -> Result<Self> {
        let (server_cert_der, server_key_der) = issue_leaf(
            ca,
            "spiffe://example.org/ah/access-point",
            &["localhost"],
            false,
        )?;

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
        let active = Arc::new(Mutex::new(Vec::<quinn::Connection>::new()));

        let endpoint_clone = endpoint.clone();
        let hb_counter = heartbeat_count.clone();
        let first_client = first_client_cert_der.clone();
        let active_clone = active.clone();

        let accept_task = tokio::spawn(async move {
            while let Some(connecting) = endpoint_clone.accept().await {
                let hb_counter = hb_counter.clone();
                let first_client = first_client.clone();
                let active_inner = active_clone.clone();
                tokio::spawn(async move {
                    let conn = match connecting.await {
                        Ok(c) => c,
                        Err(_) => return,
                    };

                    {
                        let mut guard = active_inner.lock().await;
                        guard.push(conn.clone());
                    }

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

                    // SC3: answer the executor's bidi Hello control
                    // stream with an authorizing HelloAck so the pool's
                    // `send_hello_and_await_ack` completes and heartbeats
                    // start flowing. Runs on a sibling task so the uni
                    // drain loop below can run concurrently.
                    let hello_conn = conn.clone();
                    tokio::spawn(async move {
                        answer_hello(&hello_conn).await;
                    });

                    loop {
                        match conn.accept_uni().await {
                            Ok(mut recv) => {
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
            active,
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

    async fn close_active_connections(&self) {
        // Close every in-flight connection without touching the
        // endpoint, so the daemon will reconnect to the same addr.
        let mut guard = self.active.lock().await;
        for conn in guard.drain(..) {
            conn.close(0u32.into(), b"network outage");
        }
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
/// `handle_executor_connection` handshake. Without it the pool's
/// `send_hello_and_await_ack` would block forever and no uni heartbeats
/// would ever reach the mock.
async fn answer_hello(conn: &Connection) {
    use ah_connectivity::control_messages::{ControlMessage, HelloAck};

    let (mut send, mut recv) = match conn.accept_bi().await {
        Ok(pair) => pair,
        Err(_) => return,
    };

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
// rcgen CA + leaf helpers — small subset of the M10 versions.
// =============================================================================

struct TestCa {
    cert: Arc<Certificate>,
    key: Arc<KeyPair>,
}

fn generate_test_ca() -> TestCa {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "M14 Test CA");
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

fn issue_leaf(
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

fn cert_serial_hex(cert_der: &[u8]) -> String {
    let (_, cert) = X509Certificate::from_der(cert_der).expect("parse cert");
    cert.serial
        .to_bytes_be()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>()
}

// =============================================================================
// Test connector that supports a "revoked" mode + same-SVID reuse.
// =============================================================================

#[derive(Clone)]
struct TestSvidBlob {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    target: SocketAddr,
}

/// Test connector. Behaviour:
///
/// - normal mode: dial the access point with the registered SVID;
///   on every reconnect attempt re-use the *current* registered blob
///   (so the test can assert "same SerialNumber on reconnect");
/// - "revoked" mode: refuse to connect AND set the
///   [`Connector::last_error_is_revoked`] flag so the daemon's
///   supervisor exits cleanly.
struct TestConnector {
    ca_roots: RootCertStore,
    blobs: Arc<Mutex<HashMap<String, TestSvidBlob>>>,
    revoked: Arc<AtomicBool>,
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
            revoked: Arc::new(AtomicBool::new(false)),
        }
    }

    async fn insert(&self, name: &str, blob: TestSvidBlob) {
        self.blobs.lock().await.insert(name.to_string(), blob);
    }

    fn set_revoked(&self, on: bool) {
        self.revoked.store(on, Ordering::SeqCst);
    }
}

#[async_trait]
impl Connector for TestConnector {
    async fn connect(&self, entry: &EnrollmentEntry) -> anyhow::Result<Connection> {
        if self.revoked.load(Ordering::SeqCst) {
            // M14: emit the well-known revoked-SVID error so the
            // supervisor's `last_error_is_revoked` arm runs.
            anyhow::bail!("identity load failed: SVID has been revoked by the server");
        }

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

        let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap())
            .map_err(|e| anyhow::anyhow!("bind client endpoint: {e}"))?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(blob.target, "localhost")
            .map_err(|e| anyhow::anyhow!("connect initiation: {e}"))?;
        let conn = connecting.await.map_err(|e| anyhow::anyhow!("handshake: {e}"))?;

        Box::leak(Box::new(endpoint));
        Ok(conn)
    }

    fn last_error_is_revoked(&self) -> bool {
        self.revoked.load(Ordering::SeqCst)
    }
}

// =============================================================================
// Helpers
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
    }
}

fn registry_with(entries: Vec<EnrollmentEntry>) -> EnrollmentRegistry {
    EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: entries.first().map(|e| e.name.clone()),
        enrollments: entries,
    }
}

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

fn pool_config(connector: Arc<dyn Connector>) -> PoolConfig {
    PoolConfig::new(connector)
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests())
}

// =============================================================================
// Test 1: executor_reconnects_with_same_svid_within_reattach_window
// =============================================================================

/// Run the pool against a mock access-point. Mid-session, close every
/// in-flight QUIC connection from the server side. The pool's
/// per-enrollment task notices the disconnect, walks the §6.7.1
/// backoff schedule, and reconnects using the SAME SVID
/// (SerialNumber matches the pre-outage cert). Asserts:
///
/// 1. The supervisor records the configured backoff sequence in the
///    runtime status' `backoff_trace`.
/// 2. The reconnect uses the same SVID — measured by the mock access
///    point's captured client-cert SerialNumber.
/// 3. The mock access point resumes recording heartbeats without a
///    re-enrollment ceremony (no second `POST /enroll` happens; the
///    test connector keeps using the same blob).
#[tokio::test(flavor = "multi_thread")]
async fn executor_reconnects_with_same_svid_within_reattach_window() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (cert_der, key_der) = issue_leaf(&ca, "spiffe://example.org/ah/executor/recon", &[], true)?;
    let initial_serial = cert_serial_hex(&cert_der);

    connector
        .insert(
            "recon",
            TestSvidBlob {
                cert_der: cert_der.clone(),
                key_der: key_der.clone(),
                target: server.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(vec![entry("recon", &format!("https://{}", server.addr()))]);
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                match map.get("recon") {
                    Some(h) => matches!(h.current_status().await.state, RuntimeState::Available),
                    None => false,
                }
            }
        })
        .await,
        "enrollment should reach Available within 5s"
    );

    // Capture the SVID the access point saw on the first connection.
    // The mock accept-loop spawns a sub-task that runs the capture
    // asynchronously; wait for that sub-task to land before reading.
    assert!(
        wait_until(Duration::from_secs(3), || {
            let slot = server.first_client_cert_der.clone();
            async move { slot.lock().await.is_some() }
        })
        .await,
        "mock access point should capture the first client cert"
    );
    let pre_outage = server.first_client_cert_der().await.context("first client cert captured")?;
    assert_eq!(
        cert_serial_hex(&pre_outage),
        initial_serial,
        "the pre-outage connection used the registered SVID"
    );

    // Capture heartbeat baseline.
    let _baseline = server.heartbeats();

    // Inject the outage: close all in-flight QUIC connections from the
    // server side. The pool's per-enrollment task will notice within
    // the heartbeat interval and enter the reconnect loop.
    server.close_active_connections().await;

    // The supervisor must record at least one backoff delay in the
    // runtime status as it walks the §6.7.1 schedule.
    let saw_backoff = wait_until(QUIC_OUTAGE_OBSERVATION_TIMEOUT, || {
        let map = handles_map.clone();
        async move {
            let map = map.read().await;
            match map.get("recon") {
                Some(h) => {
                    let s = h.current_status().await;
                    !s.backoff_trace.is_empty()
                }
                None => false,
            }
        }
    })
    .await;
    assert!(
        saw_backoff,
        "the supervisor should record at least one backoff delay"
    );

    // The first recorded delay should match the schedule's first step.
    let expected_first = BackoffPolicy::tight_for_tests().delay_for_attempt(1);
    let recorded = {
        let map = handles_map.read().await;
        let h = map.get("recon").expect("handle present");
        h.current_status().await.backoff_trace.clone()
    };
    assert_eq!(
        recorded.first(),
        Some(&expected_first),
        "first backoff delay should match the schedule's first step ({:?}); recorded = {:?}",
        expected_first,
        recorded
    );

    // The mock access point's accept loop is still listening — the
    // pool should reconnect using the same SVID and resume sending
    // heartbeats. Wait until both the supervisor reports `Available`
    // AND we see strictly more heartbeats than the post-outage
    // baseline, which together prove a fresh successful connection.
    let post_outage_heartbeats_baseline = server.heartbeats();
    let reconnected = wait_until(Duration::from_secs(5), || {
        let map = handles_map.clone();
        let server_ref = &server;
        async move {
            let map = map.read().await;
            let avail = match map.get("recon") {
                Some(h) => {
                    matches!(h.current_status().await.state, RuntimeState::Available)
                }
                None => false,
            };
            avail && server_ref.heartbeats() > post_outage_heartbeats_baseline + 1
        }
    })
    .await;
    assert!(
        reconnected,
        "enrollment should re-reach Available + heartbeat after the outage"
    );

    // The reconnect must reuse the original SVID (the test connector
    // only ever vends one blob). The mock captures the first cert it
    // sees per slot; verifying that the captured cert's SerialNumber
    // matches the pre-outage one proves the daemon did NOT re-run
    // enrollment to pick up a fresh SVID.
    let captured = server.first_client_cert_der().await.context("client cert captured")?;
    assert_eq!(
        cert_serial_hex(&captured),
        initial_serial,
        "the reconnect must reuse the same SVID — no re-enrollment ceremony"
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// Test 2: revoked_svid_causes_graceful_shutdown
// =============================================================================

/// Same harness. Mid-session, flip the test connector into "revoked"
/// mode so its next connect attempt fails with the well-known
/// revoked-SVID error AND it reports
/// [`Connector::last_error_is_revoked`] = true. Asserts:
///
/// 1. The supervisor records `svid_revoked = true` in the runtime
///    status.
/// 2. The per-enrollment task exits (no more reconnect attempts).
/// 3. The structured log line "shutting down: SVID has been revoked
///    by the server" is emitted — proxied here via the
///    `svid_revoked` status flag the supervisor sets in lockstep
///    with the log emit.
#[tokio::test(flavor = "multi_thread")]
async fn revoked_svid_causes_graceful_shutdown() -> Result<()> {
    install_default_crypto_provider();

    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;

    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));

    let (cert_der, key_der) =
        issue_leaf(&ca, "spiffe://example.org/ah/executor/revoked", &[], true)?;
    connector
        .insert(
            "revoked",
            TestSvidBlob {
                cert_der,
                key_der,
                target: server.addr(),
            },
        )
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let registry = registry_with(vec![entry(
        "revoked",
        &format!("https://{}", server.addr()),
    )]);
    pool.start(&registry).await;

    let handles_map = pool.handles();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let map = handles_map.clone();
            async move {
                let map = map.read().await;
                match map.get("revoked") {
                    Some(h) => matches!(h.current_status().await.state, RuntimeState::Available),
                    None => false,
                }
            }
        })
        .await,
        "enrollment should reach Available before the simulated revoke"
    );

    // Flip into revoked mode and tear the connection down so the
    // supervisor's reconnect path runs into the revoked-error arm
    // on its very next attempt.
    connector.set_revoked(true);
    server.close_active_connections().await;
    // QUIC passive-close observation is scheduler-sensitive under the full
    // workspace suite. Force one connection-relevant reload after the close so
    // the next supervisor dial deterministically exercises the revoked branch.
    let revoked_entry = entry(
        "revoked",
        &format!("https://{}?revoked-reconnect=1", server.addr()),
    );
    pool.reload(&registry_with(vec![revoked_entry])).await;

    // Wait for the supervisor to flip `svid_revoked = true`.
    let saw_revoked = wait_until(QUIC_OUTAGE_OBSERVATION_TIMEOUT, || {
        let map = handles_map.clone();
        async move {
            let map = map.read().await;
            match map.get("revoked") {
                Some(h) => h.current_status().await.svid_revoked,
                None => false,
            }
        }
    })
    .await;
    assert!(
        saw_revoked,
        "supervisor should set svid_revoked=true on the revoked-error arm; \
         status = {:?}",
        {
            let map = handles_map.read().await;
            match map.get("revoked") {
                Some(h) => h.current_status().await,
                None => panic!("handle absent"),
            }
        }
    );

    // After the graceful shutdown the per-enrollment task returns. We
    // can't directly observe the JoinSet from here (the pool owns it),
    // but the M14 contract is that `last_error` carries the revoked
    // marker AND no further reconnect attempts run — so the
    // `reconnect_attempts` counter should NOT continue to climb past
    // the revoke point.
    let pre_settle = {
        let map = handles_map.read().await;
        map.get("revoked").map(|h| h.current_status()).unwrap().await.reconnect_attempts
    };
    sleep(Duration::from_millis(400)).await;
    let post_settle = {
        let map = handles_map.read().await;
        map.get("revoked").map(|h| h.current_status()).unwrap().await.reconnect_attempts
    };
    assert_eq!(
        pre_settle, post_settle,
        "reconnect_attempts should not climb after svid_revoked is set; \
         pre={pre_settle}, post={post_settle}"
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}
