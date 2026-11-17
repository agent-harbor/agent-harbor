// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A mock fleet access point, shared by every test that drives a real
//! [`EnrollmentPool`] over real QUIC without booting a whole `ah server`.
//!
//! It speaks the subset of `access_point::handle_executor_connection` the pool
//! actually depends on: accept an mTLS QUIC connection, answer the SC3 bidi
//! `Hello` control stream with a `HelloAck`, and drain the uni heartbeat
//! streams. Everything else the real access point does (gateway claims,
//! tenancy, pull-RPC) is deliberately absent — a test that needs those needs
//! the real server, which is what the `*_e2e.rs` harnesses are for.
//!
//! Fleet Connect M3 adds one capability to it: the mock can be told to **refuse
//! a named executor's identity**, replying with the shared
//! [`HELLO_ACK_SVID_NOT_ACTIVE`] marker exactly as the real access point does
//! when `issued_svids` says the presented serial is revoked. That is the one
//! server behaviour the executor's revocation recovery hangs off, and it is
//! per-executor rather than per-endpoint precisely so a test can revoke one
//! enrollment while its siblings keep their connections (§6.7.1).
//!
//! [`EnrollmentPool`]: ah_cli::server::enrollment_pool::EnrollmentPool
//! [`HELLO_ACK_SVID_NOT_ACTIVE`]: ah_connectivity::control_messages::HELLO_ACK_SVID_NOT_ACTIVE

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use quinn::{Connection, Endpoint};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use tokio::sync::Mutex;
use x509_parser::prelude::*;

/// Per-executor bookkeeping the mock keeps so a test can tell one enrollment's
/// traffic from another's. Without this, "the sibling kept its connection"
/// would be asserted against a counter both enrollments contribute to, and a
/// bug that killed the sibling would be masked by the revoked enrollment's own
/// reconnect attempts.
#[derive(Debug, Default)]
pub struct ExecutorObservations {
    /// `Hello` control streams this executor opened, refused or not. One per
    /// completed connection attempt that got as far as the handshake.
    pub hellos: u64,
    /// `Hello`s this mock refused with the SVID-not-active marker.
    pub refusals: u64,
    /// Uni heartbeat streams drained on this executor's connections.
    pub heartbeats: u64,
    /// SVID serials (lowercase hex) this executor has presented, in order.
    pub serials: Vec<String>,
}

/// One accepted connection, paired with the slot its `Hello` publishes its
/// executor id into. Named because the pair is threaded through three places and
/// the inline type is unreadable at every one of them.
type TrackedConnection = (Arc<Mutex<Option<String>>>, quinn::Connection);

#[derive(Default)]
struct MockState {
    /// Executor ids whose SVID this access point currently treats as revoked.
    revoked: HashSet<String>,
    /// Executor ids for which every *second* `Hello` is rejected with a
    /// message that says nothing about the identity — a rejection about this
    /// **attempt**, which is what a wrong tenant, a gateway claim held by
    /// another node, or a torn control stream look like to the executor.
    ///
    /// Needed because "refused my identity" and "refused this attempt" take
    /// different paths through the supervisor, and a test that cannot
    /// interleave them cannot show that one does not corrupt the other's state.
    reject_every_other_hello: HashSet<String>,
    /// Executor ids whose `Hello` is answered by closing the whole QUIC
    /// connection with this application error code and reason instead of any
    /// `HelloAck` — what a hub that refuses, is overloaded or is shutting down
    /// looks like to the executor mid-handshake.
    close_on_hello: HashMap<String, (u32, Vec<u8>)>,
    /// Executor ids whose `Hello` is refused the way the real access point
    /// refuses one (Executor-Enrollment §4.2.1): a refusing `HelloAck` with this
    /// message, then a close with the refusal's code and fixed reason.
    refuse_hello: HashMap<String, (ah_connectivity::control_messages::HelloRefusal, String)>,
    observations: HashMap<String, ExecutorObservations>,
}

pub struct MockAccessPoint {
    endpoint: Endpoint,
    addr: SocketAddr,
    heartbeat_count: Arc<AtomicU64>,
    pub first_client_cert_der: Arc<Mutex<Option<Vec<u8>>>>,
    /// Every in-flight accepted connection so the test body can close them
    /// mid-session to simulate a network outage without killing the listener.
    ///
    /// Each is paired with the slot its `Hello` publishes its executor id into,
    /// so one enrollment's connection can be dropped while its siblings' stay
    /// up — which is the whole subject of §6.7.1's scoping rule.
    active: Arc<Mutex<Vec<TrackedConnection>>>,
    state: Arc<Mutex<MockState>>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl MockAccessPoint {
    pub async fn spawn(ca: &TestCa) -> Result<Self> {
        let (server_cert_der, server_key_der) = issue_leaf(
            ca,
            "spiffe://example.org/ah/access-point",
            &["localhost"],
            false,
        )?;

        let mut ca_roots = RootCertStore::empty();
        ca_roots.add(CertificateDer::from(ca.cert.der().to_vec()))?;

        let server_chain = vec![CertificateDer::from(server_cert_der)];
        let server_key = rustls::pki_types::PrivateKeyDer::try_from(server_key_der)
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
        let active = Arc::new(Mutex::new(Vec::<TrackedConnection>::new()));
        let state = Arc::new(Mutex::new(MockState::default()));

        let endpoint_clone = endpoint.clone();
        let hb_counter = heartbeat_count.clone();
        let first_client = first_client_cert_der.clone();
        let active_clone = active.clone();
        let state_clone = state.clone();

        let accept_task = tokio::spawn(async move {
            while let Some(connecting) = endpoint_clone.accept().await {
                let hb_counter = hb_counter.clone();
                let first_client = first_client.clone();
                let active_inner = active_clone.clone();
                let state_inner = state_clone.clone();
                tokio::spawn(async move {
                    let conn = match connecting.await {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                    // Published by `answer_hello` below; the drain loop reads it
                    // to attribute heartbeats and `close_connections_for` reads
                    // it to pick a single enrollment's connection.
                    let who: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
                    {
                        let mut guard = active_inner.lock().await;
                        guard.push((who.clone(), conn.clone()));
                    }

                    let captured_cert: Option<Vec<u8>> = (|| {
                        let identity = conn.peer_identity()?;
                        let certs = identity.downcast_ref::<Vec<CertificateDer<'static>>>()?;
                        Some(certs.first()?.as_ref().to_vec())
                    })();
                    if let Some(cert_bytes) = captured_cert.clone() {
                        let mut slot = first_client.lock().await;
                        if slot.is_none() {
                            *slot = Some(cert_bytes);
                        }
                    }

                    // SC3: answer the executor's bidi Hello control stream. The
                    // executor sends `Hello` and waits for the ack before any
                    // heartbeat, so this races nothing; it runs on a sibling
                    // task only so the uni drain loop below can start at once.
                    // The executor id it learns is published into `who` for the
                    // drain loop to attribute heartbeats with.
                    let hello_conn = conn.clone();
                    let hello_state = state_inner.clone();
                    let hello_who = who.clone();
                    let hello_serial = captured_cert.as_deref().map(cert_serial_hex);
                    tokio::spawn(async move {
                        answer_hello(&hello_conn, &hello_state, &hello_who, hello_serial).await;
                    });

                    loop {
                        match conn.accept_uni().await {
                            Ok(mut recv) => {
                                if recv.read_to_end(16).await.is_ok() {
                                    hb_counter.fetch_add(1, Ordering::SeqCst);
                                    if let Some(name) = who.lock().await.clone() {
                                        let mut state = state_inner.lock().await;
                                        state.observations.entry(name).or_default().heartbeats += 1;
                                    }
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
            state,
            accept_task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn heartbeats(&self) -> u64 {
        self.heartbeat_count.load(Ordering::SeqCst)
    }

    pub async fn first_client_cert_der(&self) -> Option<Vec<u8>> {
        self.first_client_cert_der.lock().await.clone()
    }

    /// Start refusing `executor_id`'s `Hello` with the SVID-not-active marker,
    /// as the real access point does once `issued_svids.revoked_at` is set.
    pub async fn revoke_svid_for(&self, executor_id: &str) {
        self.state.lock().await.revoked.insert(executor_id.to_string());
    }

    /// Stop refusing `executor_id` — the mint issued it a fresh identity.
    pub async fn reinstate_svid_for(&self, executor_id: &str) {
        self.state.lock().await.revoked.remove(executor_id);
    }

    /// Reject every second `Hello` from `executor_id` with a message that is
    /// **not** an identity refusal, so a test can interleave "the server would
    /// not talk to me right now" with "the server will never accept this
    /// certificate again".
    pub async fn reject_every_other_hello_for(&self, executor_id: &str) {
        self.state.lock().await.reject_every_other_hello.insert(executor_id.to_string());
    }

    /// Answer every `Hello` from `executor_id` by closing the connection with
    /// the application error `code` and `reason` (raw bytes, so a test can
    /// send a reason that is not clean text) instead of a `HelloAck`.
    pub async fn close_on_hello_for(&self, executor_id: &str, code: u32, reason: &[u8]) {
        self.state
            .lock()
            .await
            .close_on_hello
            .insert(executor_id.to_string(), (code, reason.to_vec()));
    }

    /// Refuse every `Hello` from `executor_id` as the real access point
    /// refuses one for `refusal`: a refusing `HelloAck` carrying `message`,
    /// given a bounded time to be read, then a close with the refusal's
    /// application close code and fixed reason.
    pub async fn refuse_hello_for(
        &self,
        executor_id: &str,
        refusal: ah_connectivity::control_messages::HelloRefusal,
        message: &str,
    ) {
        self.state
            .lock()
            .await
            .refuse_hello
            .insert(executor_id.to_string(), (refusal, message.to_string()));
    }

    /// Everything the mock has observed from one executor id.
    pub async fn observations(&self, executor_id: &str) -> ExecutorObservations {
        let state = self.state.lock().await;
        match state.observations.get(executor_id) {
            Some(obs) => ExecutorObservations {
                hellos: obs.hellos,
                refusals: obs.refusals,
                heartbeats: obs.heartbeats,
                serials: obs.serials.clone(),
            },
            None => ExecutorObservations::default(),
        }
    }

    /// Close every in-flight connection without touching the endpoint, so the
    /// daemon will reconnect to the same address.
    pub async fn close_active_connections(&self) {
        let mut guard = self.active.lock().await;
        for (_who, conn) in guard.drain(..) {
            conn.close(0u32.into(), b"network outage");
        }
    }

    /// Close only `executor_id`'s in-flight connections, leaving every other
    /// enrollment's alone.
    ///
    /// This is what makes "the same daemon's second enrollment keeps its
    /// connection" a real claim rather than a coincidence: a whole-endpoint
    /// close would drop the sibling too, and its inevitable reconnect would
    /// look exactly like survival.
    pub async fn close_connections_for(&self, executor_id: &str) {
        let mut guard = self.active.lock().await;
        let mut kept = Vec::with_capacity(guard.len());
        for (who, conn) in guard.drain(..) {
            if who.lock().await.as_deref() == Some(executor_id) {
                conn.close(0u32.into(), b"identity revoked");
            } else {
                kept.push((who, conn));
            }
        }
        *guard = kept;
    }

    pub async fn shutdown(self) {
        self.endpoint.close(0u32.into(), b"test shutdown");
        let _ = self.endpoint.wait_idle().await;
        self.accept_task.abort();
    }
}

/// Accept the executor's SC3 bidi control stream, read its
/// `ControlMessage::Hello`, and reply with a `HelloAck` — the minimal subset of
/// the production access point's `handle_executor_connection` handshake.
/// Without it the pool's `send_hello_and_await_ack` would block forever and no
/// uni heartbeats would ever reach the mock.
async fn answer_hello(
    conn: &Connection,
    state: &Arc<Mutex<MockState>>,
    who: &Arc<Mutex<Option<String>>>,
    serial: Option<String>,
) {
    use ah_connectivity::control_messages::{ControlMessage, HelloAck};

    let (mut send, mut recv) = match conn.accept_bi().await {
        Ok(pair) => pair,
        Err(_) => return,
    };

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut org_id = String::new();
    let mut executor_id = String::new();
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
        executor_id = hello.executor_id.clone();
    }

    use ah_connectivity::control_messages::HelloRefusal;

    let (refuse, reject_attempt, close_with, refuse_with) = {
        let mut state = state.lock().await;
        let close_with = state.close_on_hello.get(&executor_id).cloned();
        let refuse_with = state.refuse_hello.get(&executor_id).cloned();
        let revoked = state.revoked.contains(&executor_id);
        let alternating = state.reject_every_other_hello.contains(&executor_id);
        let obs = state.observations.entry(executor_id.clone()).or_default();
        obs.hellos += 1;
        // Every second Hello, when armed: a per-attempt rejection takes
        // precedence over the identity refusal, so the two interleave.
        let reject_attempt = alternating && obs.hellos.is_multiple_of(2);
        let refuse = revoked && !reject_attempt;
        if refuse {
            obs.refusals += 1;
        }
        if let Some(serial) = serial {
            obs.serials.push(serial);
        }
        (refuse, reject_attempt, close_with, refuse_with)
    };
    *who.lock().await = Some(executor_id);

    if let Some((code, reason)) = close_with {
        conn.close(quinn::VarInt::from_u32(code), &reason);
        return;
    }

    // The refusal the real access point would close the connection with after
    // this `HelloAck`; `None` for an accepted `Hello`.
    let mut refusal = None;
    let ack = if let Some((refused_for, message)) = refuse_with {
        refusal = Some(refused_for);
        HelloAck {
            org_id,
            authorized: false,
            message: Some(message),
            authorized_at: chrono::Utc::now(),
        }
    } else if reject_attempt {
        refusal = Some(HelloRefusal::GatewayClaimHeld);
        HelloAck {
            org_id,
            authorized: false,
            // Deliberately NOT the SVID marker: this is the shape of a
            // rejection about the attempt, which `hello_ack_refused_for_svid`
            // must not classify as an identity refusal.
            message: Some("gateway claim is held by another node".to_string()),
            authorized_at: chrono::Utc::now(),
        }
    } else if refuse {
        refusal = Some(HelloRefusal::SvidNotActive);
        HelloAck {
            org_id,
            authorized: false,
            // The exact contract constant, not a paraphrase: the executor's
            // recovery path matches on it.
            message: Some(ah_connectivity::control_messages::HELLO_ACK_SVID_NOT_ACTIVE.to_string()),
            authorized_at: chrono::Utc::now(),
        }
    } else {
        HelloAck {
            org_id,
            authorized: true,
            message: Some("mock access point: welcome".to_string()),
            authorized_at: chrono::Utc::now(),
        }
    };
    if let Ok(bytes) = serde_json::to_vec(&ControlMessage::HelloAck(ack)) {
        let _ = send.write_all(&bytes).await;
        let _ = send.finish();
        // Match the real access point: a refusal that the peer never reads is
        // indistinguishable from a transport error, and the executor would
        // reconnect forever instead of re-minting.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), send.stopped()).await;
    }
    // …and, like the real access point, close a refused connection with the
    // code and reason that name the refusal.
    if let Some(refusal) = refusal {
        conn.close(
            quinn::VarInt::from_u32(refusal.close_code()),
            refusal.close_reason().as_bytes(),
        );
    }
}

// =============================================================================
// rcgen CA + leaf helpers
// =============================================================================

pub struct TestCa {
    pub cert: Arc<Certificate>,
    pub key: Arc<KeyPair>,
}

pub fn generate_test_ca() -> TestCa {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Fleet Test CA");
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

pub fn issue_leaf(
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

pub fn cert_serial_hex(cert_der: &[u8]) -> String {
    let (_, cert) = X509Certificate::from_der(cert_der).expect("parse cert");
    cert.serial
        .to_bytes_be()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>()
}

// =============================================================================
// Test connector that dials the mock, with a "revoked" mode and SVID swapping
// =============================================================================

/// The identity material one enrollment dials with, as the test holds it.
///
/// Swappable at runtime ([`TestConnector::insert`]) because Fleet Connect M3's
/// recovery is precisely "get a *different* SVID and dial again": a fixture
/// that could only ever vend one certificate could not tell a re-mint that
/// worked from one that changed nothing.
#[derive(Clone)]
pub struct TestSvidBlob {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub target: SocketAddr,
}

/// Test connector. Behaviour:
///
/// - normal mode: dial the access point with the currently registered SVID for
///   the enrollment, so a test can assert "same SerialNumber on reconnect" or
///   swap the blob and assert the opposite;
/// - "revoked" mode: refuse to connect AND report
///   [`Connector::last_error_is_revoked`], which is the connect-time half of
///   the §2.4.1 revocation path (the Hello-time half is the mock access point's
///   [`MockAccessPoint::revoke_svid_for`]).
///
/// [`Connector`]: ah_cli::server::enrollment_pool::Connector
/// [`Connector::last_error_is_revoked`]: ah_cli::server::enrollment_pool::Connector::last_error_is_revoked
pub struct TestConnector {
    ca_roots: RootCertStore,
    blobs: Arc<Mutex<HashMap<String, TestSvidBlob>>>,
    revoked: Arc<std::sync::atomic::AtomicBool>,
    /// Every `connect` call that got as far as looking up a blob, per
    /// enrollment. A rate-limit test needs to know how often the executor dialed
    /// and not only how often it minted.
    connects: Arc<Mutex<HashMap<String, u64>>>,
}

impl TestConnector {
    pub fn new(ca_cert_der: Vec<u8>) -> Self {
        let mut ca_roots = RootCertStore::empty();
        ca_roots
            .add(CertificateDer::from(ca_cert_der))
            .expect("add ca to test connector roots");
        Self {
            ca_roots,
            blobs: Arc::new(Mutex::new(HashMap::new())),
            revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            connects: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn insert(&self, name: &str, blob: TestSvidBlob) {
        self.blobs.lock().await.insert(name.to_string(), blob);
    }

    pub fn set_revoked(&self, on: bool) {
        self.revoked.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub async fn connects_for(&self, name: &str) -> u64 {
        self.connects.lock().await.get(name).copied().unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::Connector for TestConnector {
    async fn connect(
        &self,
        entry: &ah_enroll_config::EnrollmentEntry,
    ) -> anyhow::Result<quinn::Connection> {
        if self.revoked.load(std::sync::atomic::Ordering::SeqCst) {
            // Emit the well-known revoked-SVID error so the supervisor's
            // `last_error_is_revoked` arm runs.
            anyhow::bail!("identity load failed: SVID has been revoked by the server");
        }
        *self.connects.lock().await.entry(entry.name.clone()).or_insert(0) += 1;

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
        let key = rustls::pki_types::PrivateKeyDer::try_from(blob.key_der)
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
        self.revoked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

// =============================================================================
// Shared pool fixtures
// =============================================================================

/// An enrollment row whose identity the [`TestConnector`] supplies.
///
/// `bootstrap_source` is `None`, so the pool's `derive_hello_identity` falls
/// back to the row's name for both the executor id and the org id — which is
/// what lets a test name an executor the mock access point can revoke.
pub fn entry(name: &str, remote: &str) -> ah_enroll_config::EnrollmentEntry {
    ah_enroll_config::EnrollmentEntry {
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
        state: ah_enroll_config::EnrollmentState::Active,
        // These fixtures stand in for rows a human enrolled (§2.3); the
        // daemon-owned `auto` provenance (§2.4.4) is exercised in
        // `ah-enroll-config`'s registry round-trip test and in
        // `fleet_reconcile.rs`.
        source: ah_enroll_config::EnrollmentSource::Operator,
        last_error: None,
        operations_config: None,
    }
}

pub fn registry_with(
    entries: Vec<ah_enroll_config::EnrollmentEntry>,
) -> ah_enroll_config::EnrollmentRegistry {
    ah_enroll_config::EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: entries.first().map(|e| e.name.clone()),
        enrollments: entries,
    }
}

/// Poll `pred` until it holds or `deadline` elapses, then evaluate it once more
/// so the caller's assertion reports the final state rather than a stale one.
pub async fn wait_until<F, Fut>(deadline: std::time::Duration, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = tokio::time::Instant::now();
    while start.elapsed() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    pred().await
}

/// A pool config with millisecond-scale schedules so a `Degraded → Lost` cycle
/// completes inside a test's deadline.
pub fn pool_config(
    connector: Arc<dyn ah_cli::server::enrollment_pool::Connector>,
) -> ah_cli::server::enrollment_pool::PoolConfig {
    ah_cli::server::enrollment_pool::PoolConfig::new(connector)
        .with_backoff(ah_cli::server::enrollment_pool::BackoffPolicy::tight_for_tests())
        .with_heartbeat(ah_cli::server::enrollment_pool::HeartbeatPolicy::tight_for_tests())
}
