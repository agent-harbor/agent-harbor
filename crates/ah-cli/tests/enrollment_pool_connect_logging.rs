// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's connect loop logs each attempt and an expired identity
//! without flooding the log during an outage (specs/Fleet-Observability.md
//! § 8, `executor_connect_attempt` and `enrollment_identity_expired`): the
//! first attempt of a streak is logged at INFO or WARN, the repeats at DEBUG.
//!
//! The connector is a stub that fails every dial, and the expired identity's
//! renewal is sent to a port nothing listens on. Both are the point, not
//! shortcuts: what is tested is the pool's own logging of its retries, which
//! needs a hub that is not there, and a stub or a closed port produces that
//! without a hub, a CA or a network. The pool runs on the test's
//! current-thread runtime, so its spawned task logs to the test's subscriber.

use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, PoolConfig,
};
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
};
use async_trait::async_trait;

/// Fails every dial and counts them.
#[derive(Default)]
struct RefusingConnector {
    dials: AtomicUsize,
}

#[async_trait]
impl Connector for RefusingConnector {
    async fn connect(&self, _entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("the hub is not there")
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log lock")).into_owned()
    }

    /// The log lines that carry `event=<name>`.
    fn event_lines(&self, name: &str) -> Vec<String> {
        let needle = format!("event=\"{name}\"");
        let bare = format!("event={name} ");
        self.text()
            .lines()
            .filter(|line| line.contains(&needle) || line.contains(&bare))
            .map(str::to_string)
            .collect()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn subscriber(log: &Captured) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish()
}

fn entry(name: &str) -> EnrollmentEntry {
    EnrollmentEntry {
        name: name.to_string(),
        remote_server: "https://fleet.invalid".to_string(),
        fleet_url: Some("https://operator:secret@hub.invalid:4433/?token=x".to_string()),
        identity_provider: IdentityProviderKind::Files,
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
        source: EnrollmentSource::Auto,
        last_error: None,
        operations_config: None,
    }
}

/// An enrollment whose own SVID, in the identity directory the pool renews,
/// expired on 2020-01-02. Its renewal goes to `remote_server`.
fn expired_identity_entry(state_dir: &Path, name: &str, remote_server: &str) -> EnrollmentEntry {
    let identity_dir = state_dir.join(name);
    std::fs::create_dir_all(&identity_dir).expect("identity dir");
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
    params.subject_alt_names.push(rcgen::SanType::URI(
        "spiffe://test.example/ah/executor/vm-1".try_into().expect("SAN"),
    ));
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(2020, 1, 2);
    let key = rcgen::KeyPair::generate().expect("key");
    let cert = params.self_signed(&key).expect("self-sign");
    std::fs::write(identity_dir.join("cert.pem"), cert.pem()).expect("cert");
    std::fs::write(identity_dir.join("key.pem"), key.serialize_pem()).expect("key");
    std::fs::write(identity_dir.join("ca.pem"), cert.pem()).expect("ca");
    let bootstrap = state_dir.join("bootstrap.json");
    let mut file = std::fs::File::create(&bootstrap).expect("bootstrap");
    writeln!(file, r#"{{"vm_id":"vm-1","org_id":"org-1"}}"#).expect("bootstrap");

    EnrollmentEntry {
        remote_server: remote_server.to_string(),
        fleet_url: None,
        identity_provider: IdentityProviderKind::Spiffe,
        bootstrap_source: Some(bootstrap),
        ..entry(name)
    }
}

async fn start(connector: Arc<RefusingConnector>, entry: EnrollmentEntry) -> EnrollmentPool {
    let config = PoolConfig::new(connector)
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests());
    let pool = EnrollmentPool::new(config);
    pool.start(&EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: None,
        enrollments: vec![entry],
    })
    .await;
    pool
}

/// Wait until the enrollment has failed `attempts` times in a row.
async fn wait_for_failures(pool: &EnrollmentPool, attempts: u32) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let handles = pool.list().await;
        let (_, handle) = handles.first().expect("the enrollment is in the pool");
        if handle.current_status().await.reconnect_attempts >= attempts {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the enrollment did not fail {attempts} times"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_failing_hub_logs_the_first_attempt_at_info_and_the_retries_at_debug() {
    let log = Captured::default();
    let _guard = tracing::subscriber::set_default(subscriber(&log));
    let connector = Arc::new(RefusingConnector::default());
    let pool = start(connector.clone(), entry("flaky")).await;
    wait_for_failures(&pool, 3).await;
    pool.shutdown().await;

    let lines = log.event_lines("executor_connect_attempt");
    assert!(lines.len() >= 3, "every attempt is logged:\n{}", log.text());
    assert!(
        lines[0].contains(" INFO ") && lines[0].contains("attempt=1"),
        "the first attempt of the streak is INFO: {}",
        lines[0]
    );
    for line in &lines[1..] {
        assert!(line.contains(" DEBUG "), "a retry is DEBUG: {line}");
    }
    assert!(lines[1].contains("attempt=2"), "{}", lines[1]);
    for line in &lines {
        assert!(line.contains("enrollment=flaky"), "{line}");
        // The address dialed, without the URL's credentials or query.
        assert!(
            line.contains("dialed_address=https://hub.invalid:4433"),
            "{line}"
        );
        assert!(
            !line.contains("secret") && !line.contains("token=x"),
            "{line}"
        );
    }
    assert!(connector.dials.load(Ordering::SeqCst) >= 3);
}

/// A hub that completes the QUIC handshake and closes every connection at
/// once, as one that refuses the executor's Hello does. Its connector dials it
/// over real loopback QUIC.
struct ClosingHub {
    addr: std::net::SocketAddr,
    roots: Arc<rustls::RootCertStore>,
    client: quinn::Endpoint,
    _server: quinn::Endpoint,
}

impl ClosingHub {
    fn start() -> Self {
        ah_connectivity::install_default_crypto_provider();
        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec!["hub.test".into()]).expect("cert");
        let cert_der = cert.der().clone();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(key_pair.serialize_der()),
        );
        let mut crypto = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key)
            .expect("server crypto");
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let server_config = quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("QUIC server"),
        ));
        let server = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().expect("addr"))
            .expect("bind the hub");
        let addr = server.local_addr().expect("hub addr");
        let accepting = server.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                if let Ok(connection) = incoming.await {
                    connection.close(0u32.into(), b"refused");
                }
            }
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("trust the hub");
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().expect("addr")).expect("client");
        Self {
            addr,
            roots: Arc::new(roots),
            client,
            _server: server,
        }
    }
}

#[async_trait]
impl Connector for ClosingHub {
    async fn connect(&self, _entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        let mut crypto = rustls::ClientConfig::builder()
            .with_root_certificates(self.roots.clone())
            .with_no_client_auth();
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let config = quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(crypto)?,
        ));
        Ok(self.client.connect_with(config, self.addr, "hub.test")?.await?)
    }
}

/// specs/Fleet-Observability.md § 3.1: "a reconnect does not end a streak".
/// A hub that takes the connection and drops it at once has not recovered,
/// so its reconnects are retries of one streak: one INFO, then DEBUG.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_hub_that_drops_every_connection_is_one_streak() {
    let log = Captured::default();
    let _guard = tracing::subscriber::set_default(subscriber(&log));
    let hub = Arc::new(ClosingHub::start());
    let config = PoolConfig::new(hub)
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests());
    let pool = EnrollmentPool::new(config);
    pool.start(&EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: None,
        enrollments: vec![entry("dropped")],
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while log.event_lines("executor_connect_attempt").len() < 4 {
        assert!(
            Instant::now() < deadline,
            "the pool did not reconnect:\n{}",
            log.text()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pool.shutdown().await;

    let lines = log.event_lines("executor_connect_attempt");
    assert!(
        log.text().contains("QUIC connection up"),
        "the dials reached the hub (vacuity guard):\n{}",
        log.text()
    );
    assert!(lines[0].contains(" INFO "), "{}", lines[0]);
    for line in &lines[1..] {
        assert!(
            line.contains(" DEBUG "),
            "a reconnect is a retry of the streak: {line}"
        );
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn an_expired_unrenewable_identity_is_warned_about_once_per_outage() {
    // Nothing listens on the discard port, so the renewal of the expired SVID
    // fails every time and the pool backs off without dialing.
    const NOBODY: &str = "http://127.0.0.1:9";
    let state_dir = tempfile::tempdir().expect("state dir");
    let log = Captured::default();
    let _guard = tracing::subscriber::set_default(subscriber(&log));
    let connector = Arc::new(RefusingConnector::default());
    let pool = start(
        connector.clone(),
        expired_identity_entry(state_dir.path(), "lapsed", NOBODY),
    )
    .await;
    wait_for_failures(&pool, 3).await;
    pool.shutdown().await;

    let lines = log.event_lines("enrollment_identity_expired");
    assert!(
        lines.len() >= 3,
        "every attempt finds it expired:\n{}",
        log.text()
    );
    assert!(
        lines[0].contains(" WARN "),
        "the first is WARN: {}",
        lines[0]
    );
    for line in &lines[1..] {
        assert!(line.contains(" DEBUG "), "a repeat is DEBUG: {line}");
    }
    for line in &lines {
        assert!(line.contains("enrollment=lapsed"), "{line}");
        assert!(line.contains("not_after=2020-01-02T00:00:00Z"), "{line}");
    }
    assert_eq!(
        connector.dials.load(Ordering::SeqCst),
        0,
        "an expired SVID is never presented"
    );
}
