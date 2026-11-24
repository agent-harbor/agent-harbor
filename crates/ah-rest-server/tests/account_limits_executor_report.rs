// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Executor → server account-limit reporting (milestone AL17 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Multi-device synchronization,
//! "Executor → server").
//!
//! * `e2e_enrolled_executor_reports_observations_over_quic`: an enrolled
//!   executor (the production `EnrollmentPool`, its identity from a bootstrap
//!   payload, presenting a real SVID over mTLS QUIC) records proxy
//!   observations for a session in its own database with the proxy's real
//!   limit recorder (sink (a), `DaemonDatabaseSink`). They reach the server's
//!   store through the production gateway connection handler
//!   (`ah_cli::agent::access_point::handle_executor_connection`) with
//!   `device_id` = the executor id. The executor's database restored from a
//!   copy taken before the delivery reports the same batch again: it is
//!   acknowledged and adds no row.
//! * `an_executor_report_is_stored_once_under_its_svid_*`: the server half
//!   (`ah_rest_server::enrollment::account_limits::report_executor_observations`)
//!   on SQLite and PostgreSQL: the device is the SVID's executor, a replay is
//!   acknowledged without a row, a renumbered executor is told where to
//!   resume, and a report naming another executor, a malformed batch and a
//!   gateway without a database store nothing.
//! * `the_retention_timer_stops_on_a_login_without_account_limit_grants_on_postgres`:
//!   the AL18 retention timer, on the same restricted login a hosted gateway
//!   has, stops after one refused pass instead of warning every hour.
//!
//! The PostgreSQL leg needs `DATABASE_URL` (the ephemeral cluster the test
//! recipes and `scripts/with-ephemeral-postgres.sh` provide); its absence
//! fails the test rather than skipping it.
//!
//! # Mocks
//!
//! - **The executor's connector** dials the in-process gateway with a test
//!   SVID issued by a throwaway CA, as the production connector dials with
//!   the SVID its identity provider hands it. Justification: the enrollment
//!   mint and SPIRE are not under test, and the gateway verifies the
//!   certificate chain and binds the `Hello` to the SVID exactly as in
//!   production.
//! - **No provider.** The session's responses are invented unified limit
//!   headers handed to the real recorder; nothing reaches a provider, and the
//!   executor runs no collector or scheduler.
//!
//! Every identifier is invented. Each test logs to its own file and prints
//! the path only on failure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_account_limits::{LimitProvider, ObservationId, WindowKind};
use ah_executor_control_proto::ReportAccountLimitObservations;
use ah_executor_control_proto::account_limits::{
    BAD_REQUEST_CODE, EXECUTOR_MISMATCH_CODE, LOCAL_SEQ_CONFLICT_CODE, UNAVAILABLE_CODE,
};
use ah_local_db::{
    AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig, PostgresConfig, SslMode, WindowKey,
};
use ah_rest_api_contract::{AccountLimitObservationUpload, AccountLimitObservationsBatch};
use ah_rest_server::enrollment::account_limits::{
    executor_device_id, report_executor_observations,
};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
};

const STEP_TIMEOUT: Duration = Duration::from_secs(60);
const TRUST_DOMAIN: &str = "executors.agentharbor.test";
/// The executor host's device id, under which its sessions' proxies record.
const EXECUTOR_HOST_DEVICE: &str = "a17e0000000000000000000000000001";
const ACCOUNT: &str = "claude:work-a";

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-account-limits-executor-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uniq()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("test log: {}", self.path.display());
        }
    }
}

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// The executor PKI
// ---------------------------------------------------------------------------

struct Pki {
    ca_cert: Certificate,
    ca_key: KeyPair,
}

struct Leaf {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
}

impl Pki {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, "AL17 executor test CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let ca_key = KeyPair::generate().expect("CA key");
        let ca_cert = params.self_signed(&ca_key).expect("self-sign the CA");
        Self { ca_cert, ca_key }
    }

    fn leaf(&self, spiffe_id: &str, dns_names: &[&str], client: bool) -> Leaf {
        let mut params =
            CertificateParams::new(dns_names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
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
        let key = KeyPair::generate().expect("leaf key");
        let cert = params.signed_by(&key, &self.ca_cert, &self.ca_key).expect("sign the leaf");
        Leaf {
            cert_der: cert.der().to_vec(),
            key_der: key.serialize_der(),
        }
    }

    fn roots(&self) -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca_cert.der().clone()).expect("trust the executor CA");
        roots
    }
}

fn executor_spiffe_id(executor_id: &str) -> String {
    format!("spiffe://{TRUST_DOMAIN}/ah/executor/{executor_id}")
}

// ---------------------------------------------------------------------------
// The gateway: the production connection handler over the server's store
// ---------------------------------------------------------------------------

struct Gateway {
    addr: std::net::SocketAddr,
    accept: tokio::task::JoinHandle<()>,
}

impl Gateway {
    /// A gateway over `database`; `None` is a gateway without a store, which
    /// answers every report `unavailable`.
    async fn start(pki: &Pki, database: Option<Arc<Database>>) -> Self {
        ah_connectivity::install_default_crypto_provider();
        let server_leaf = pki.leaf(
            &format!("spiffe://{TRUST_DOMAIN}/ah/access-point"),
            &["localhost"],
            false,
        );
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(pki.roots()))
            .build()
            .expect("client verifier");
        let mut crypto = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(
                    server_leaf.cert_der,
                )],
                rustls::pki_types::PrivateKeyDer::try_from(server_leaf.key_der)
                    .expect("server key"),
            )
            .expect("gateway TLS config");
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let server_config = quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("QUIC config"),
        ));
        let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
            .expect("bind the gateway endpoint");
        let addr = endpoint.local_addr().expect("gateway address");
        if let Some(database) = &database {
            ah_local_db::ServerNodeStore::new(database.pool())
                .register(
                    &ah_cli::agent::access_point::gateway_node_id(),
                    env!("CARGO_PKG_VERSION"),
                    &addr.to_string(),
                )
                .await
                .expect("register the gateway node");
        }
        let context = ah_cli::agent::access_point::ExecutorConnectionContext {
            registry: ah_cli::agent::access_point::ExecutorRegistry::new(),
            presence: None,
            // A workstation access point's organization (tenant zero).
            expected_tenant_id: DEFAULT_TENANT_ID.to_string(),
            database,
            executor_router: None,
            host_registry: None,
            credential_key: None,
            recording_upload_tokens: None,
        };
        let accept = tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let Ok(connection) = incoming.await else {
                    continue;
                };
                let context = context.clone();
                tokio::spawn(async move {
                    let _ = ah_cli::agent::access_point::handle_executor_connection(
                        connection, context,
                    )
                    .await;
                });
            }
        });
        Self { addr, accept }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

// ---------------------------------------------------------------------------
// The executor: the production enrollment pool
// ---------------------------------------------------------------------------

/// Dials the gateway presenting the executor's SVID (see the header).
struct SvidConnector {
    client: quinn::ClientConfig,
    gateway: std::net::SocketAddr,
    endpoints: std::sync::Mutex<Vec<quinn::Endpoint>>,
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::Connector for SvidConnector {
    async fn connect(
        &self,
        _entry: &ah_enroll_config::EnrollmentEntry,
    ) -> anyhow::Result<quinn::Connection> {
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
        endpoint.set_default_client_config(self.client.clone());
        let connection = endpoint.connect(self.gateway, "localhost")?.await?;
        self.endpoints
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(endpoint);
        Ok(connection)
    }
}

fn executor_client_config(pki: &Pki, svid: &Leaf) -> quinn::ClientConfig {
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(pki.roots())
        .with_client_auth_cert(
            vec![rustls::pki_types::CertificateDer::from(
                svid.cert_der.clone(),
            )],
            rustls::pki_types::PrivateKeyDer::try_from(svid.key_der.clone()).expect("client key"),
        )
        .expect("executor TLS config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("QUIC client config"),
    ))
}

/// Enroll executor `executor_id` with the gateway and report the
/// observations of `database` while connected.
async fn start_executor(
    pki: &Pki,
    gateway: &Gateway,
    executor_id: &str,
    dir: &Path,
    database: Arc<Database>,
) -> ah_cli::server::enrollment_pool::EnrollmentPool {
    let svid = pki.leaf(&executor_spiffe_id(executor_id), &[], true);
    let bootstrap = dir.join(format!("{executor_id}-{}-bootstrap.json", uniq()));
    std::fs::write(
        &bootstrap,
        serde_json::json!({"vm_id": executor_id, "tenant_id": DEFAULT_TENANT_ID}).to_string(),
    )
    .expect("write the bootstrap payload");
    let mut entry = ah_enroll_config::EnrollmentEntry::new(
        executor_id.to_string(),
        "https://hub.invalid".to_string(),
    );
    entry.bootstrap_source = Some(bootstrap);
    let connector = Arc::new(SvidConnector {
        client: executor_client_config(pki, &svid),
        gateway: gateway.addr,
        endpoints: std::sync::Mutex::new(Vec::new()),
    });
    let pool = ah_cli::server::enrollment_pool::EnrollmentPool::new(
        ah_cli::server::enrollment_pool::PoolConfig::new(connector)
            .with_backoff(ah_cli::server::enrollment_pool::BackoffPolicy::tight_for_tests())
            .with_heartbeat(ah_cli::server::enrollment_pool::HeartbeatPolicy {
                interval: Duration::from_secs(1),
            })
            .with_account_limits_reporting(
                ah_cli::server::enrollment_pool::AccountLimitsReporting::new(
                    database,
                    EXECUTOR_HOST_DEVICE,
                ),
            ),
    );
    pool.start(&ah_enroll_config::EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: Some(executor_id.to_string()),
        enrollments: vec![entry],
    })
    .await;
    pool
}

/// Invented unified limit headers of one response: the 5-hour window at
/// `five_hour` and the weekly one at `weekly` (fractions).
fn unified_headers(five_hour: &str, weekly: &str) -> Vec<(String, String)> {
    let reset = |secs: i64| ((now_ms() / 1000) + secs).to_string();
    vec![
        (
            "anthropic-ratelimit-unified-5h-utilization".into(),
            five_hour.into(),
        ),
        ("anthropic-ratelimit-unified-5h-reset".into(), reset(3_600)),
        (
            "anthropic-ratelimit-unified-5h-status".into(),
            "allowed".into(),
        ),
        (
            "anthropic-ratelimit-unified-7d-utilization".into(),
            weekly.into(),
        ),
        (
            "anthropic-ratelimit-unified-7d-reset".into(),
            reset(3 * 86_400),
        ),
        (
            "anthropic-ratelimit-unified-7d-status".into(),
            "allowed".into(),
        ),
    ]
}

async fn history(db: &Database, kind: WindowKind) -> Vec<ah_local_db::LimitObservationRow> {
    AccountLimitStore::new(db.pool())
        .history(
            DEFAULT_TENANT_ID,
            WindowKey {
                account_id: ACCOUNT,
                window_kind: kind,
                scope: "",
            },
            None,
            1_000,
        )
        .await
        .expect("history")
}

/// `(device, observation id, local_seq)` of every history row of the
/// account, both windows.
async fn history_rows(db: &Database) -> Vec<(String, String, i64)> {
    let mut rows = Vec::new();
    for kind in [WindowKind::Rolling5h, WindowKind::Weekly] {
        for row in history(db, kind).await {
            rows.push((
                row.observation.values.device_id.clone(),
                row.observation.values.observation_id.as_str().to_string(),
                row.local_seq,
            ));
        }
    }
    rows.sort();
    rows
}

/// `(window kind, device, observation id, used %)` of the latest rows.
async fn latest_rows(db: &Database) -> Vec<(String, String, String, Option<f64>)> {
    AccountLimitStore::new(db.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
        .await
        .expect("latest windows")
        .into_iter()
        .map(|row| {
            (
                row.values.window_kind.as_str().to_string(),
                row.values.device_id,
                row.values.observation_id.as_str().to_string(),
                row.values.used_percent,
            )
        })
        .collect()
}

async fn acked_through(db: &Database, executor_id: &str) -> i64 {
    AccountLimitStore::new(db.pool())
        .sync_cursor(DEFAULT_TENANT_ID, &format!("executor:{executor_id}"))
        .await
        .expect("cursor")
        .map(|cursor| cursor.last_acked_local_seq)
        .unwrap_or(0)
}

async fn wait_for<F, Fut>(log: &mut TestLog, what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !done().await {
        if tokio::time::Instant::now() > deadline {
            log.line(format!("timed out {what}"));
            panic!("timed out {what}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    log.line(format!("done: {what}"));
}

/// Give this test process an executor-local database of its own
/// (`AH_DAEMON_DB_PATH`, where the enrollment pool keeps its epoch fence and
/// command journal). Set before the runtime starts; the directory lives as
/// long as the returned guard.
fn isolate_executor_journal() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("the executor-local database directory");
    // SAFETY-equivalent: set before any thread of this test process starts.
    std::env::set_var("AH_DAEMON_DB_PATH", dir.path().join("journal.sqlite"));
    dir
}

#[test]
fn e2e_enrolled_executor_reports_observations_over_quic() {
    let _journal = isolate_executor_journal();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(enrolled_executor_reports_observations_over_quic());
}

async fn enrolled_executor_reports_observations_over_quic() {
    let mut log = TestLog::new("e2e_enrolled_executor_reports_observations_over_quic");
    let work = tempfile::tempdir().expect("tempdir");
    let server_db = Arc::new(
        Database::open_sqlite_path(&work.path().join("server.sqlite"), &PoolConfig::default())
            .await
            .expect("the server's database"),
    );
    let pki = Pki::new();
    let gateway = Gateway::start(&pki, Some(server_db.clone())).await;
    let executor_id = format!("exec-al17-{}", uuid::Uuid::new_v4().simple());
    // The device the server stores the executor's observations under.
    let executor_device = executor_device_id(&executor_id);

    // A session on the executor: its proxy records two responses' unified
    // headers into the executor's database (sink (a)), under the executor
    // host's device id.
    let executor_db_path = work.path().join("executor-daemon.sqlite");
    let recorder = llm_api_proxy::account_limits::AccountLimitRecorder::new(
        Arc::new(llm_api_proxy::account_limits::DaemonDatabaseSink::new(
            executor_db_path.clone(),
            DEFAULT_TENANT_ID.to_string(),
        )),
        ah_domain_types::AgentSoftware::Claude,
        EXECUTOR_HOST_DEVICE.to_string(),
    );
    recorder.record_response("work-a", None, unified_headers("0.25", "0.5"));
    assert!(
        recorder.drain(STEP_TIMEOUT).await,
        "the first write finished"
    );
    recorder.record_response("work-a", None, unified_headers("0.4", "0.55"));
    assert!(
        recorder.drain(STEP_TIMEOUT).await,
        "the second write finished"
    );
    drop(recorder);
    let executor_db = Arc::new(
        Database::open_sqlite_path(&executor_db_path, &PoolConfig::default())
            .await
            .expect("the executor's database"),
    );
    let recorded = history_rows(&executor_db).await;
    log.line(format!("recorded on the executor: {recorded:?}"));
    assert_eq!(
        recorded.len(),
        4,
        "two windows of two responses: {recorded:?}"
    );
    assert!(
        recorded.iter().all(|(device, _, _)| device == EXECUTOR_HOST_DEVICE),
        "the proxy recorded under the executor host's device: {recorded:?}"
    );
    let max_seq = recorded.iter().map(|(_, _, seq)| *seq).max().expect("rows");

    // A copy of the executor's database before anything was reported: a
    // restored backup that reports the same observations again.
    let restored_path = work.path().join("executor-restored.sqlite");
    sqlx::query(&format!("VACUUM INTO '{}'", restored_path.display()))
        .execute(executor_db.pool())
        .await
        .expect("copy the executor's database");

    // Before any executor reported, the server holds nothing.
    assert!(history_rows(&server_db).await.is_empty());

    let pool = start_executor(
        &pki,
        &gateway,
        &executor_id,
        work.path(),
        executor_db.clone(),
    )
    .await;
    wait_for(&mut log, "until the server holds every observation", || {
        let server_db = server_db.clone();
        async move { history_rows(&server_db).await.len() == 4 }
    })
    .await;
    wait_for(
        &mut log,
        "until the executor's cursor is acknowledged",
        || {
            let executor_db = executor_db.clone();
            let executor_id = executor_id.clone();
            async move { acked_through(&executor_db, &executor_id).await == max_seq }
        },
    )
    .await;

    let stored = history_rows(&server_db).await;
    log.line(format!("stored on the server: {stored:?}"));
    // The same observations, numbered as the executor numbered them, under
    // the executor id: the device comes from the SVID, never the payload.
    let expected: Vec<(String, String, i64)> = recorded
        .iter()
        .map(|(_, id, seq)| (executor_device.clone(), id.clone(), *seq))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut stored_sorted = stored.clone();
    stored_sorted.sort();
    assert_eq!(stored_sorted, expected);
    let latest = latest_rows(&server_db).await;
    log.line(format!("server latest rows: {latest:?}"));
    assert_eq!(latest.len(), 2, "{latest:?}");
    for (kind, device, _, used) in &latest {
        assert_eq!(device, &executor_device, "{kind} is the executor's window");
        let expected_used = if kind == WindowKind::Rolling5h.as_str() {
            40.0
        } else {
            55.0
        };
        assert!(
            used.is_some_and(|used| (used - expected_used).abs() < 1e-6),
            "{kind}: the newer reading wins: {used:?}"
        );
    }
    let progress = AccountLimitStore::new(server_db.pool())
        .device_ingest_progress(DEFAULT_TENANT_ID, &executor_device)
        .await
        .expect("progress")
        .expect("the executor's ingest progress");
    log.line(format!("server progress: {progress:?}"));
    assert_eq!(progress.last_ingested_local_seq, max_seq);
    // The executor's own clock is the server's here: the skew is near zero.
    assert!(progress.clock_skew_ms.abs() < 30_000, "{progress:?}");
    pool.shutdown().await;

    // The restored copy reports the same batch again: acknowledged, and no
    // row is added or changed.
    let restored_db = Arc::new(
        Database::open_sqlite_path(&restored_path, &PoolConfig::default())
            .await
            .expect("the restored database"),
    );
    assert_eq!(acked_through(&restored_db, &executor_id).await, 0);
    let replay = start_executor(
        &pki,
        &gateway,
        &executor_id,
        work.path(),
        restored_db.clone(),
    )
    .await;
    wait_for(&mut log, "until the replayed batch is acknowledged", || {
        let restored_db = restored_db.clone();
        let executor_id = executor_id.clone();
        async move { acked_through(&restored_db, &executor_id).await == max_seq }
    })
    .await;
    replay.shutdown().await;
    let after = history_rows(&server_db).await;
    log.line(format!("after the replay: {after:?}"));
    assert_eq!(after, stored, "a replayed batch adds no row");
    assert_eq!(
        latest_rows(&server_db).await,
        latest,
        "nor changes a latest row"
    );
}

// ---------------------------------------------------------------------------
// The server half on both backends
// ---------------------------------------------------------------------------

fn upload(local_seq: i64, observed_at_ms: i64, used_percent: f64) -> AccountLimitObservationUpload {
    AccountLimitObservationUpload {
        observation_id: ObservationId::generate(observed_at_ms).as_str().to_string(),
        local_seq,
        account_id: ACCOUNT.to_string(),
        agent: "claude".to_string(),
        limit_provider: LimitProvider::Anthropic.as_str().to_string(),
        window_kind: WindowKind::Rolling5h.as_str().to_string(),
        scope: String::new(),
        label: Some("five_hour".to_string()),
        used_percent: Some(used_percent),
        used: None,
        limit_value: None,
        unit: None,
        status: "ok".to_string(),
        reset_at_ms: Some(observed_at_ms + 3_600_000),
        window_seconds: Some(18_000),
        observed_at_raw_ms: observed_at_ms,
        reset_basis: "absolute".to_string(),
        source: "proxy_header".to_string(),
        source_detail: Some("anthropic-ratelimit-unified".to_string()),
    }
}

fn report(
    executor_id: &str,
    observations: Vec<AccountLimitObservationUpload>,
) -> ReportAccountLimitObservations {
    ReportAccountLimitObservations {
        executor_id: executor_id.to_string(),
        batch: serde_json::to_value(AccountLimitObservationsBatch {
            sent_at_ms: now_ms(),
            observations,
            refreshed: Vec::new(),
            facts: Vec::new(),
            roster: None,
            device_status: None,
            bindings: Vec::new(),
        })
        .expect("encode the batch"),
    }
}

async fn exercise_server_half(log: &mut TestLog, db: &Database) {
    let org = format!("org-al17-{}", uuid::Uuid::new_v4().simple());
    let executor = format!("exec-al17-{}", uuid::Uuid::new_v4().simple());
    let store = AccountLimitStore::new(db.pool());
    let device = executor_device_id(&executor);
    let count = |org: String| async move {
        AccountLimitStore::new(db.pool())
            .history(
                &org,
                WindowKey {
                    account_id: ACCOUNT,
                    window_kind: WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                1_000,
            )
            .await
            .expect("history")
    };
    let t0 = now_ms() - 60_000;
    let batch = vec![upload(1, t0, 10.0), upload(2, t0 + 1_000, 20.0)];

    // A report naming another executor than the SVID is refused, nothing
    // stored.
    let refused = report_executor_observations(
        Some(db),
        &executor,
        &org,
        &report("exec-someone-else", batch.clone()),
    )
    .await
    .expect_err("another executor's claim");
    assert_eq!(refused.code, EXECUTOR_MISMATCH_CODE);
    // No database, and a batch that is not a batch.
    let refused =
        report_executor_observations(None, &executor, &org, &report(&executor, batch.clone()))
            .await
            .expect_err("no database");
    assert_eq!(refused.code, UNAVAILABLE_CODE);
    let malformed = ReportAccountLimitObservations {
        executor_id: executor.clone(),
        batch: serde_json::json!({"observations": "not a list"}),
    };
    let refused = report_executor_observations(Some(db), &executor, &org, &malformed)
        .await
        .expect_err("malformed");
    assert_eq!(refused.code, BAD_REQUEST_CODE);
    let mut out_of_order = batch.clone();
    out_of_order.reverse();
    let refused =
        report_executor_observations(Some(db), &executor, &org, &report(&executor, out_of_order))
            .await
            .expect_err("out of order");
    assert_eq!(refused.code, BAD_REQUEST_CODE);
    assert!(
        count(org.clone()).await.is_empty(),
        "nothing refused is stored"
    );
    assert!(store.device_ingest_progress(&org, &device).await.expect("progress").is_none());

    // Stored under the SVID's executor (`executor:<id>`), acknowledged with
    // its last number, in the SVID's organization only.
    let reported =
        report_executor_observations(Some(db), &executor, &org, &report(&executor, batch.clone()))
            .await
            .expect("stored");
    log.line(format!("reported: {reported:?}"));
    assert_eq!(reported.acked_through_seq, 2);
    let rows = count(org.clone()).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.observation.values.device_id == device));
    assert!(
        count(DEFAULT_TENANT_ID.to_string()).await.iter().all(|row| row
            .observation
            .values
            .device_id
            != device),
        "another organization holds none of them"
    );
    let latest = store.latest_windows(&org, Some(ACCOUNT)).await.expect("latest");
    assert_eq!(latest[0].values.device_id, device);
    assert_eq!(latest[0].values.used_percent, Some(20.0));

    // A replay is acknowledged and stores nothing more.
    let replayed =
        report_executor_observations(Some(db), &executor, &org, &report(&executor, batch.clone()))
            .await
            .expect("replay acknowledged");
    assert_eq!(replayed.acked_through_seq, 2);
    assert_eq!(count(org.clone()).await.len(), 2, "a replay adds no row");

    // An executor that lost its database numbers a new observation 1 again:
    // told where to resume, nothing stored; renumbered, it is stored once.
    let fresh = upload(1, t0 + 2_000, 30.0);
    let conflict = report_executor_observations(
        Some(db),
        &executor,
        &org,
        &report(&executor, vec![fresh.clone()]),
    )
    .await
    .expect_err("a reused number");
    assert_eq!(conflict.code, LOCAL_SEQ_CONFLICT_CODE);
    assert_eq!(conflict.resume_after_seq, Some(2));
    assert_eq!(count(org.clone()).await.len(), 2);
    let mut renumbered = fresh;
    renumbered.local_seq = 3;
    let stored = report_executor_observations(
        Some(db),
        &executor,
        &org,
        &report(&executor, vec![renumbered]),
    )
    .await
    .expect("renumbered");
    assert_eq!(stored.acked_through_seq, 3);
    assert_eq!(count(org.clone()).await.len(), 3);
}

#[tokio::test]
async fn an_executor_report_is_stored_once_under_its_svid_on_sqlite() {
    let mut log = TestLog::new("an_executor_report_is_stored_once_under_its_svid_on_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("server.sqlite"), &PoolConfig::default())
        .await
        .expect("SQLite");
    exercise_server_half(&mut log, &db).await;
}

#[tokio::test]
async fn an_executor_report_is_stored_once_under_its_svid_on_postgres() {
    let mut log = TestLog::new("an_executor_report_is_stored_once_under_its_svid_on_postgres");
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("PostgreSQL opens and migrates");
    exercise_server_half(&mut log, &db).await;
}

// ---------------------------------------------------------------------------
// A gateway that stores no reports
// ---------------------------------------------------------------------------

/// Everything the test's subscriber prints, to count the gateway's refusals.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<std::sync::Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn count(&self, needle: &str) -> usize {
        let bytes = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        String::from_utf8_lossy(&bytes).matches(needle).count()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The audit event of every refused report (`report_executor_observations`).
const REFUSED_EVENT: &str = "account_limits_executor_report_refused";

/// Review of milestone AL17: a gateway that stores no reports (here one
/// without a database; equally an older gateway, or a hosted one whose login
/// may not write the account-limit tables) answers the same on every
/// attempt. The executor asks it once per connection, not once per round of
/// its backoff (1 s, 2 s, 4 s, ... 30 s), so neither side logs a refusal
/// every round for as long as the connection lasts.
#[test]
fn an_executor_asks_a_gateway_that_stores_nothing_once_per_connection() {
    let _journal = isolate_executor_journal();
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    // One thread runs the gateway and the executor, so the scoped subscriber
    // sees every event of both.
    let _subscriber = tracing::subscriber::set_default(subscriber);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(executor_asks_a_gateway_that_stores_nothing_once(logs));
}

async fn executor_asks_a_gateway_that_stores_nothing_once(logs: CapturedLogs) {
    let mut log =
        TestLog::new("an_executor_asks_a_gateway_that_stores_nothing_once_per_connection");
    let work = tempfile::tempdir().expect("tempdir");
    let pki = Pki::new();
    let gateway = Gateway::start(&pki, None).await;
    let executor_id = format!("exec-al17-{}", uuid::Uuid::new_v4().simple());

    // One observation to report.
    let executor_db_path = work.path().join("executor-daemon.sqlite");
    let recorder = llm_api_proxy::account_limits::AccountLimitRecorder::new(
        Arc::new(llm_api_proxy::account_limits::DaemonDatabaseSink::new(
            executor_db_path.clone(),
            DEFAULT_TENANT_ID.to_string(),
        )),
        ah_domain_types::AgentSoftware::Claude,
        EXECUTOR_HOST_DEVICE.to_string(),
    );
    recorder.record_response("work-a", None, unified_headers("0.25", "0.5"));
    assert!(recorder.drain(STEP_TIMEOUT).await, "the write finished");
    drop(recorder);
    let executor_db = Arc::new(
        Database::open_sqlite_path(&executor_db_path, &PoolConfig::default())
            .await
            .expect("the executor's database"),
    );
    assert!(!history_rows(&executor_db).await.is_empty());

    let pool = start_executor(
        &pki,
        &gateway,
        &executor_id,
        work.path(),
        executor_db.clone(),
    )
    .await;
    wait_for(&mut log, "for the gateway's first refusal", || {
        let logs = logs.clone();
        async move { logs.count(REFUSED_EVENT) >= 1 }
    })
    .await;
    // Long enough for three more rounds of the backoff (at 1 s, 3 s and 7 s).
    tokio::time::sleep(Duration::from_secs(9)).await;
    let refusals = logs.count(REFUSED_EVENT);
    log.line(format!("refusals after 9 s: {refusals}"));
    assert_eq!(refusals, 1, "asked once on this connection");
    assert_eq!(
        acked_through(&executor_db, &executor_id).await,
        0,
        "nothing was acknowledged"
    );
    pool.shutdown().await;
}

/// A migrated PostgreSQL database (`DATABASE_URL`, opened by the cluster's
/// superuser) and the same database through a fresh login with no grant on
/// any table, as a hosted server's logins hold none on the account-limit
/// tables. Returns `(owner, restricted, role)`; drop the role with
/// [`drop_restricted_login`].
async fn restricted_postgres() -> (Database, Database, String) {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let owner = Database::open_postgres(&url, &config)
        .await
        .expect("PostgreSQL opens and migrates");
    let role = format!("al_restricted_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE ROLE {role} LOGIN"))
        .execute(owner.pool())
        .await
        .expect("create the restricted login");
    let mut restricted_url = url::Url::parse(&url).expect("DATABASE_URL parses");
    restricted_url.set_username(&role).expect("set the login");
    restricted_url.set_password(None).expect("no password (trust)");
    let restricted =
        Database::connect_existing_postgres(restricted_url.as_str(), &PoolConfig::default())
            .await
            .expect("the restricted login connects");
    (owner, restricted, role)
}

/// Close `restricted` and drop its login.
async fn drop_restricted_login(owner: &Database, restricted: Database, role: &str) {
    restricted.pool().close().await;
    sqlx::query(&format!("DROP ROLE {role}"))
        .execute(owner.pool())
        .await
        .expect("drop the restricted login");
}

/// Review of milestone AL17: a database login that may not write the
/// account-limit tables (a hosted gateway's `ah_executor_gateway`, which
/// holds only the gateway control plane; the tables are unserved on a hosted
/// server) stores nothing on any attempt, so the gateway answers
/// `unavailable`, which the executor does not repeat on that connection,
/// rather than `internal`, which it retries every round.
#[tokio::test]
async fn a_gateway_login_without_account_limit_grants_answers_unavailable_on_postgres() {
    let mut log = TestLog::new(
        "a_gateway_login_without_account_limit_grants_answers_unavailable_on_postgres",
    );
    let (owner, restricted, role) = restricted_postgres().await;

    let executor = format!("exec-al17-{}", uuid::Uuid::new_v4().simple());
    let t0 = now_ms() - 60_000;
    let refused = report_executor_observations(
        Some(&restricted),
        &executor,
        DEFAULT_TENANT_ID,
        &report(&executor, vec![upload(1, t0, 10.0)]),
    )
    .await
    .expect_err("the login may not store");
    log.line(format!("refused: {refused:?}"));
    assert_eq!(refused.code, UNAVAILABLE_CODE);
    assert!(
        history(&owner, WindowKind::Rolling5h).await.iter().all(|row| row
            .observation
            .values
            .device_id
            != executor_device_id(&executor)),
        "nothing stored"
    );
    drop_restricted_login(&owner, restricted, &role).await;
}

/// Review of milestone AL18: the history retention timer runs on every open
/// server, a hosted one included, whose login holds no grant on the
/// account-limit tables. Its pass there fails the same every hour, so it
/// stops after the first ([`PassOutcome::Stop`], told once) instead of
/// warning hourly; with the owner's login the same pass prunes and goes on.
#[tokio::test]
async fn the_retention_timer_stops_on_a_login_without_account_limit_grants_on_postgres() {
    use ah_rest_server::account_limits::retention::{PassOutcome, prune_once, prune_pass};
    use ah_rest_server::account_limits::sync::SyncStatusHandle;
    let mut log = TestLog::new(
        "the_retention_timer_stops_on_a_login_without_account_limit_grants_on_postgres",
    );
    let (owner, restricted, role) = restricted_postgres().await;
    let sync = SyncStatusHandle::default();
    let now = now_ms();

    let error = prune_once(&restricted, Some(EXECUTOR_HOST_DEVICE), &sync, now)
        .await
        .expect_err("the login may not read the history");
    log.line(format!("refused: {error}"));
    assert!(
        ah_rest_server::account_limits::login_cannot_reach_tables(&error),
        "a permission refusal: {error}"
    );
    assert_eq!(
        prune_pass(&restricted, Some(EXECUTOR_HOST_DEVICE), &sync, now).await,
        PassOutcome::Stop,
        "the timer stops"
    );
    assert_eq!(
        prune_pass(&owner, Some(EXECUTOR_HOST_DEVICE), &sync, now).await,
        PassOutcome::Continue,
        "a login that may prune goes on"
    );
    drop_restricted_login(&owner, restricted, &role).await;
}

// ---------------------------------------------------------------------------
// Milestone AL39: an executor reports its credential facts
// ---------------------------------------------------------------------------

/// Invented secrets of the executor's credentials; the facts derived from
/// them, which the executor reports, must carry none.
const AL39_SECRET_MARKERS: [&str; 2] = [
    "sk-ant-oat01-AL39EXECMARKER-access-31f0",
    "sk-ant-ort01-AL39EXECMARKER-refresh-8d2c",
];

#[test]
fn e2e_al39_an_executor_reports_its_credential_facts() {
    let _journal = isolate_executor_journal();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(an_executor_reports_its_credential_facts());
}

/// AL39 (spec § "Push: every collection point to the hub"): the facts of the
/// credentials an enrolled executor holds, derived on the executor as a
/// daemon derives its own (AL6), reach the server over its SVID-authenticated
/// QUIC connection and are stored under `executor:<executor id>`; the
/// server's list shows them for the account, and nothing secret. A report
/// carrying a roster is refused `bad_request` and stores nothing of its
/// batch.
async fn an_executor_reports_its_credential_facts() {
    let mut log = TestLog::new("e2e_al39_an_executor_reports_its_credential_facts");
    let work = tempfile::tempdir().expect("tempdir");
    let server_db = Arc::new(
        Database::open_sqlite_path(&work.path().join("server.sqlite"), &PoolConfig::default())
            .await
            .expect("the server's database"),
    );
    let pki = Pki::new();
    let gateway = Gateway::start(&pki, Some(server_db.clone())).await;
    let executor_id = format!("exec-al39-{}", uuid::Uuid::new_v4().simple());
    let executor_device = executor_device_id(&executor_id);

    // The executor holds work-a's OAuth credential; its facts are derived
    // and stored in its database under the executor host's device, as the
    // executor's daemon does.
    let credentials = ah_credentials::CredentialsConfig {
        storage_path: Some(work.path().join("executor-credentials")),
        ..Default::default()
    };
    let account =
        ah_credentials::Account::new("work-a".to_string(), ah_credentials::AgentSoftware::Claude);
    let mut registry = ah_credentials::types::AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("registry");
    let expires_at = now_ms() + 6 * 3_600_000;
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &account,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": AL39_SECRET_MARKERS[0],
            "refreshToken": AL39_SECRET_MARKERS[1],
            "expiresAt": expires_at,
            "subscriptionType": "max"
        }}),
        None,
        None,
    )
    .await
    .expect("the credential fixture");
    let derived = ah_credentials::account_limits::derive_registry_credential_facts(
        &credentials,
        EXECUTOR_HOST_DEVICE,
        chrono::Utc::now(),
    )
    .await
    .expect("derive the executor's facts");
    assert_eq!(derived.len(), 1, "{derived:?}");
    let executor_db = Arc::new(
        Database::open_sqlite_path(&work.path().join("executor.sqlite"), &PoolConfig::default())
            .await
            .expect("the executor's database"),
    );
    let executor_store = AccountLimitStore::new(executor_db.pool());
    for facts in &derived {
        assert!(
            executor_store
                .upsert_credential_facts(DEFAULT_TENANT_ID, facts, now_ms())
                .await
                .expect("store the executor's facts")
        );
    }

    let pool = start_executor(
        &pki,
        &gateway,
        &executor_id,
        work.path(),
        executor_db.clone(),
    )
    .await;
    let server_store = AccountLimitStore::new(server_db.pool());
    wait_for(
        &mut log,
        "until the server holds the executor's facts",
        || {
            let server_db = server_db.clone();
            let executor_device = executor_device.clone();
            async move {
                AccountLimitStore::new(server_db.pool())
                    .credential_facts(DEFAULT_TENANT_ID, Some(ACCOUNT))
                    .await
                    .expect("facts")
                    .iter()
                    .any(|facts| facts.device_id == executor_device)
            }
        },
    )
    .await;
    pool.shutdown().await;
    let stored = server_store
        .credential_facts(DEFAULT_TENANT_ID, Some(ACCOUNT))
        .await
        .expect("facts");
    log.line(format!("stored facts: {stored:?}"));
    assert_eq!(stored.len(), 1, "the executor's facts only: {stored:?}");
    let mut expected = derived[0].clone();
    expected.device_id = executor_device.clone();
    assert_eq!(
        stored[0], expected,
        "stored as derived, under the SVID's executor"
    );

    // The server's list shows them for the account.
    let list = ah_rest_server::handlers::account_limits::read_account_limits_list(
        server_db.pool(),
        None,
        DEFAULT_TENANT_ID,
        &Default::default(),
        now_ms(),
    )
    .await
    .expect("the server's list");
    let listed = list
        .accounts
        .iter()
        .find(|listed| listed.account_id == ACCOUNT)
        .expect("work-a is listed");
    let facts = listed
        .credentials
        .iter()
        .find(|facts| facts.device_id == executor_device)
        .expect("the executor's facts are listed");
    assert_eq!(facts.credential_kind.as_deref(), Some("rotating-token"));
    assert_eq!(facts.access_expires_at_ms, Some(expires_at));
    let encoded = serde_json::to_string(&list).expect("encode the list");
    for marker in AL39_SECRET_MARKERS {
        assert!(!encoded.contains(marker), "the list holds secret material");
    }
    for facts in &stored {
        let encoded = format!("{facts:?}");
        for marker in AL39_SECRET_MARKERS {
            assert!(
                !encoded.contains(marker),
                "a stored facts row holds secret material"
            );
        }
    }

    // A report carrying a roster is malformed and stores nothing of its
    // batch: neither its window nor its facts.
    let at = now_ms();
    let mut batch = AccountLimitObservationsBatch {
        sent_at_ms: at,
        observations: vec![upload(1, at - 1_000, 77.0)],
        refreshed: Vec::new(),
        facts: vec![ah_rest_server::account_limits::sync::facts_upload_of(
            &ah_account_limits::CredentialFacts {
                observed_at_ms: at,
                observation_id: ObservationId::generate(at),
                ..derived[0].clone()
            },
        )],
        roster: Some(ah_rest_api_contract::AccountLimitsRoster {
            accounts: vec![ah_rest_api_contract::AccountLimitsRosterAccount {
                account_id: ACCOUNT.to_string(),
                agent: "claude".to_string(),
                name: "work-a".to_string(),
                created_at_ms: None,
            }],
        }),
        device_status: None,
        bindings: Vec::new(),
    };
    let report = |batch: &AccountLimitObservationsBatch| ReportAccountLimitObservations {
        executor_id: executor_id.clone(),
        batch: serde_json::to_value(batch).expect("encode the batch"),
    };
    let refused = report_executor_observations(
        Some(&server_db),
        &executor_id,
        DEFAULT_TENANT_ID,
        &report(&batch),
    )
    .await
    .expect_err("a report with a roster is refused");
    assert_eq!(refused.code, BAD_REQUEST_CODE);
    // A device status is refused alike.
    batch.roster = None;
    batch.device_status = Some(ah_rest_api_contract::AccountLimitsDeviceStatus::default());
    let refused = report_executor_observations(
        Some(&server_db),
        &executor_id,
        DEFAULT_TENANT_ID,
        &report(&batch),
    )
    .await
    .expect_err("a report with a device status is refused");
    assert_eq!(refused.code, BAD_REQUEST_CODE);
    assert_eq!(
        server_store
            .credential_facts(DEFAULT_TENANT_ID, Some(ACCOUNT))
            .await
            .expect("facts"),
        stored,
        "the refused reports' facts were not stored"
    );
    assert!(
        history(&server_db, WindowKind::Rolling5h).await.iter().all(|row| row
            .observation
            .values
            .used_percent
            != Some(77.0)),
        "nor their windows"
    );
    assert_eq!(
        server_store.roster_union(DEFAULT_TENANT_ID).await.expect("rosters"),
        None
    );
    assert!(
        server_store
            .device_statuses(DEFAULT_TENANT_ID, now_ms())
            .await
            .expect("statuses")
            .is_empty()
    );
    // The same report without the roster or status is stored, and names
    // `facts` as accepted.
    batch.device_status = None;
    let reported = report_executor_observations(
        Some(&server_db),
        &executor_id,
        DEFAULT_TENANT_ID,
        &report(&batch),
    )
    .await
    .expect("a report with facts is stored");
    assert_eq!(reported.accepted, ["facts"]);
    drop(gateway);
}
