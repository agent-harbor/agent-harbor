// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code prints progress diagnostics into its own log file.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Fleet Connect M2's lower-layer verification entries.
//!
//! These drive `ah_cli::fleet`'s reconciliation pass directly — the layer where
//! the §2.4.4 ownership rule and the `daemon.accept-remote-tasks` mode are
//! actually decided — plus the real `ah login --bootstrap-token-file` binary for the
//! concurrency entry.
//!
//! * `test_reconcile_leaves_operator_rows_untouched`
//! * `test_accept_remote_tasks_off_suppresses_auto_rows`
//! * `test_reconcile_and_enroll_install_do_not_tear_registry`
//!
//! plus regression tests for two sign-ins to one hub, which hold one executor
//! identity (`test_two_sessions_for_one_hub_converge_to_one_live_row`,
//! `test_a_second_sign_in_to_one_hub_parks_the_older_row_without_reminting_it`),
//! for an expired SVID the enrollment cannot renew
//! (`test_a_refused_svid_renewal_is_final_for_that_serial`,
//! `test_an_expired_svid_that_cannot_be_renewed_is_not_presented`), and for a
//! device whose enrollment another identity holds
//! (`test_enrollment_already_active_is_not_minted_again_until_rearmed`).
//!
//! # Stand-ins
//!
//! The platform's self-enroll route and the hub's renewal route are small axum
//! servers that count requests: the assertions are about how often the daemon
//! asks, which a real server would not count for the test. The pool's
//! connector is a stub that records dials and never connects: these tests
//! decide which rows the pool runs and whether a row dials at all, and a real
//! QUIC access point adds nothing to either answer. The pool's re-mint
//! recovery is `CountingRemint`, which counts calls and always fails
//! transiently: the tests assert only that a refused serial is answered with a
//! re-mint rather than a renewal or a dial, and the real self-enroll re-mint is
//! covered end to end in `fleet_connect_m3.rs`. Everything else (the
//! registry, the session store, the identity files, the pool's supervisor and
//! renewal code) is the production code against a real temporary directory.
//!
//! The end-to-end entries (real server, real daemon, real QUIC) live in
//! `fleet_connect_m2_e2e.rs`.

use ah_process_output::ReliableOutput;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::enroll::paths::EnrollmentPaths;
use ah_cli::fleet::{FleetContext, reconcile_once};
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
    RegistryLock,
};
use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, routing::post};
use serde_json::json;

// =============================================================================
// Shared fixtures
// =============================================================================

/// Per-test log file. On success nothing is printed; a failing assertion quotes
/// the path and size so the full detail is one `cat` away without flooding a
/// context window (see `docs/contributors/Designing-Automated-Tests.md`).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let dir = PathBuf::from("target").join("test-logs").join("ah-cli").join("fleet-reconcile");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"").expect("create test log");
        Self { path }
    }

    fn record(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open test log");
        let _ = writeln!(file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// A throwaway host: its own enrollment state directory and its own login
/// session store, so nothing here can read or write the developer's state.
struct Host {
    _tmp: tempfile::TempDir,
    paths: EnrollmentPaths,
    session_path: PathBuf,
}

impl Host {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let state_dir = tmp.path().join("state").join("agent-harbor").join("enrollment-daemon");
        std::fs::create_dir_all(&state_dir).expect("create state dir");
        let session_path = tmp.path().join("credentials").join("vault").join("session.json");
        Self {
            paths: EnrollmentPaths {
                state_dir,
                control_socket: tmp.path().join("enroll.sock"),
            },
            session_path,
            _tmp: tmp,
        }
    }

    fn context(&self, accept_remote_tasks: bool) -> FleetContext {
        FleetContext {
            paths: self.paths.clone(),
            session_path: self.session_path.clone(),
            accept_remote_tasks,
            declared: Default::default(),
        }
    }

    fn registry_path(&self) -> PathBuf {
        self.paths.registry_path()
    }

    fn load_registry(&self) -> EnrollmentRegistry {
        EnrollmentRegistry::load_or_default(&self.registry_path()).expect("load registry")
    }

    fn save_registry(&self, registry: &EnrollmentRegistry) {
        registry.save_atomic(&self.registry_path()).expect("save registry");
    }

    /// Stage the identity material a connected enrollment would have on disk,
    /// in the exact place the production connector writes it.
    fn stage_identity(&self, name: &str) {
        let dir = self.paths.per_enrollment_dir(name).join(name);
        std::fs::create_dir_all(&dir).expect("create identity dir");
        std::fs::write(dir.join("cert.pem"), format!("CERT for {name}\n")).expect("write cert");
        std::fs::write(dir.join("key.pem"), format!("KEY for {name}\n")).expect("write key");
        std::fs::write(dir.join("ca.pem"), format!("CA for {name}\n")).expect("write ca");
        std::fs::write(
            self.paths.per_enrollment_dir(name).join("bootstrap.json"),
            json!({ "vm_id": format!("exec-{name}") }).to_string(),
        )
        .expect("write bootstrap");
    }

    fn identity_bytes(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.paths.per_enrollment_dir(name).join(name).join("cert.pem")).ok()
    }

    /// Write the session store `ah login` would have produced.
    fn write_sessions(&self, servers: &[&str]) {
        std::fs::create_dir_all(self.session_path.parent().expect("vault dir"))
            .expect("create vault dir");
        let mut map = serde_json::Map::new();
        for server in servers {
            map.insert(
                (*server).to_string(),
                json!({
                    "server": server,
                    "access_token": format!("access-for-{server}"),
                    "refresh_token": format!("refresh-for-{server}"),
                    "device_name": "fleet-reconcile-test-host",
                }),
            );
        }
        std::fs::write(
            &self.session_path,
            serde_json::to_vec(&json!({ "sessions": map })).expect("encode sessions"),
        )
        .expect("write session store");
    }

    fn sessions_raw(&self) -> serde_json::Value {
        let bytes = std::fs::read(&self.session_path).expect("read session store");
        serde_json::from_slice(&bytes).expect("parse session store")
    }
}

fn operator_row(name: &str, server: &str) -> EnrollmentEntry {
    EnrollmentEntry {
        name: name.to_string(),
        remote_server: server.to_string(),
        fleet_url: Some(format!("https://fleet.{name}:4433")),
        identity_provider: IdentityProviderKind::Spiffe,
        identity_spiffe_socket: None,
        identity_cert: None,
        identity_key: None,
        identity_vault_addr: None,
        identity_vault_mount: None,
        identity_vault_role: None,
        identity_vault_token: None,
        identity_exec_command: None,
        bootstrap_source: None,
        // Deliberately NOT the default: the entry says "leaves every operator
        // row, **its state**, and its identity material intact", so the state
        // has to be something a reconciliation pass could plausibly clobber.
        state: EnrollmentState::Paused,
        source: EnrollmentSource::Operator,
        last_error: None,
        operations_config: None,
    }
}

fn auto_row(paths: &EnrollmentPaths, name: &str, server: &str) -> EnrollmentEntry {
    let mut row = EnrollmentEntry::new(name, server).with_source(EnrollmentSource::Auto);
    row.identity_provider = IdentityProviderKind::Spiffe;
    row.bootstrap_source = Some(paths.per_enrollment_dir(name).join("bootstrap.json"));
    row.fleet_url = Some(format!("https://fleet.{name}:4433"));
    row
}

// =============================================================================
// test_reconcile_leaves_operator_rows_untouched
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// Reconciliation with zero platform sessions removes every auto row and leaves
/// every operator row, its state, and its identity material intact.
///
/// This is the §2.4.4 invariant in its sharpest form: the pass is given the one
/// input that makes it want to delete everything it owns, and must still not
/// reach past the rows it owns. A pass that tore down by name, or by "no
/// matching session", rather than by provenance, fails here.
#[tokio::test]
async fn test_reconcile_leaves_operator_rows_untouched() -> Result<()> {
    let log = TestLog::create("test_reconcile_leaves_operator_rows_untouched");
    let host = Host::new();

    // Two operator rows (one of them paused, one of them the registry default)
    // and two auto rows, all with identity material on disk.
    let mut registry = EnrollmentRegistry::default();
    registry.upsert(operator_row("build-farm", "https://build-farm.example"));
    let mut second_operator = operator_row("shared-mac", "https://shared-mac.example");
    second_operator.state = EnrollmentState::Active;
    registry.upsert(second_operator);
    registry.upsert(auto_row(
        &host.paths,
        "laptop.example",
        "https://laptop.example",
    ));
    registry.upsert(auto_row(
        &host.paths,
        "work.example",
        "https://work.example",
    ));
    registry.set_default("build-farm").expect("default names an existing row");
    host.save_registry(&registry);
    for name in ["build-farm", "shared-mac", "laptop.example", "work.example"] {
        host.stage_identity(name);
    }
    let operator_identity_before = [
        host.identity_bytes("build-farm").expect("operator identity staged"),
        host.identity_bytes("shared-mac").expect("operator identity staged"),
    ];
    let operator_rows_before: Vec<EnrollmentEntry> = registry
        .enrollments
        .iter()
        .filter(|row| !row.is_daemon_owned())
        .cloned()
        .collect();

    // Zero platform sessions: the session store does not exist at all, which is
    // exactly the state `ah logout` leaves on a single-server host.
    assert!(
        !host.session_path.exists(),
        "fixture must start with no platform sessions; {}",
        log.context()
    );

    let ctx = host.context(true);
    let (summary, _registry) = reconcile_once(&ctx).await.context("reconcile")?;
    log.record(format!("summary={}", summary.to_json()));

    // --- Every auto row is gone, identity and all -------------------------
    let after = host.load_registry();
    let mut removed = summary.removed.clone();
    removed.sort();
    assert_eq!(
        removed,
        vec!["laptop.example".to_string(), "work.example".to_string()],
        "both auto rows must be reported removed; {}",
        log.context()
    );
    for name in ["laptop.example", "work.example"] {
        assert!(
            after.get(name).is_none(),
            "auto row '{name}' must be gone from the registry; {}",
            log.context()
        );
        assert!(
            !host.paths.per_enrollment_dir(name).exists(),
            "auto row '{name}' must have had its identity material wiped; {}",
            log.context()
        );
    }

    // --- Every operator row survives byte-for-byte ------------------------
    for before in &operator_rows_before {
        let now = after.get(&before.name).unwrap_or_else(|| {
            panic!(
                "operator row '{}' must survive reconciliation; {}",
                before.name,
                log.context()
            )
        });
        assert_eq!(
            now,
            before,
            "operator row '{}' must be untouched in every field (state included); {}",
            before.name,
            log.context()
        );
    }
    assert_eq!(
        after.default.as_deref(),
        Some("build-farm"),
        "the registry default must still name the operator row it named before; {}",
        log.context()
    );
    for (name, before) in [
        ("build-farm", &operator_identity_before[0]),
        ("shared-mac", &operator_identity_before[1]),
    ] {
        assert_eq!(
            host.identity_bytes(name).as_ref(),
            Some(before),
            "operator row '{name}' must keep its identity material byte-for-byte; {}",
            log.context()
        );
    }

    let mut untouched = summary.operator_rows_untouched.clone();
    untouched.sort();
    assert_eq!(
        untouched,
        vec!["build-farm".to_string(), "shared-mac".to_string()],
        "the summary must name the operator rows it declined to touch; {}",
        log.context()
    );
    Ok(())
}

// =============================================================================
// test_accept_remote_tasks_off_suppresses_auto_rows
// =============================================================================

/// A stand-in for the platform's self-enroll route that **counts** the mints it
/// is asked for.
///
/// The count is the point. "Produces no auto enrollment" could be satisfied by
/// a reconciler that mints a capability, burns the user's rate-limit budget,
/// registers the device server-side and then merely declines to write the row —
/// which is not what the mode means. Asserting zero requests reached the route
/// is what makes the assertion about the mode rather than about the file.
#[derive(Clone, Default)]
struct MintCounter {
    mints: Arc<AtomicUsize>,
    /// The executor id every mint answers with, as a real hub does for one
    /// `(user, device_id)` pair (Executor-Enrollment.md §2.4.1: "the mint is
    /// keyed by the stable `device_id`"). `None` answers a fresh id per mint.
    executor_id: Option<String>,
}

async fn start_mint_counter() -> (SocketAddr, MintCounter, tokio::task::JoinHandle<()>) {
    start_mint_server(None).await
}

/// [`start_mint_counter`], answering every mint with `executor_id` and
/// [`SHARED_FLEET_URL`]: one hub, one device, however many URLs reach it.
async fn start_mint_server(
    executor_id: Option<&str>,
) -> (SocketAddr, MintCounter, tokio::task::JoinHandle<()>) {
    let state = MintCounter {
        mints: Arc::default(),
        executor_id: executor_id.map(str::to_string),
    };
    let app = Router::new()
        .route(
            "/api/v1/executors/self-enroll",
            post(|State(state): State<MintCounter>| async move {
                let n = state.mints.fetch_add(1, Ordering::SeqCst);
                let expires_at_unix = chrono::Utc::now().timestamp() + 600;
                // The shared-executor server answers with a token whose `exp`
                // the daemon can read, as a real hub's is: the reconciler
                // treats a staged capability it cannot date as spent, and the
                // duplicate tests depend on a fresh mint counting as the
                // newest issuance. The legacy counter keeps its opaque token
                // so the tests written against it keep their meaning.
                let token = match state.executor_id {
                    Some(_) => format!(
                        "e30.{}.sig-{n}",
                        base64::Engine::encode(
                            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                            json!({ "exp": expires_at_unix }).to_string(),
                        )
                    ),
                    None => format!("token-{n}"),
                };
                Json(json!({
                    "executor_id": state.executor_id.clone().unwrap_or_else(|| format!("exec-{n}")),
                    "bootstrap_token": token,
                    "expires_at_unix": expires_at_unix,
                    "fleet_url": SHARED_FLEET_URL,
                }))
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mint counter");
    let addr = listener.local_addr().expect("mint counter addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, state, handle)
}

/// Fleet Connect M2 verification entry.
///
/// With `daemon.accept-remote-tasks = false`, a valid platform session produces
/// no auto enrollment while remote fleet access and credential sync still work.
///
/// The second half is what makes the mode honest rather than a disguised
/// logout: Configuration.md §Keys says the platform session, credential sync
/// and remote-fleet access all keep working and "this machine simply
/// contributes no capacity".
#[tokio::test]
async fn test_accept_remote_tasks_off_suppresses_auto_rows() -> Result<()> {
    let log = TestLog::create("test_accept_remote_tasks_off_suppresses_auto_rows");
    let host = Host::new();
    let (addr, counter, server) = start_mint_counter().await;
    let platform = format!("http://{addr}");
    host.write_sessions(&[&platform]);
    let sessions_before = host.sessions_raw();
    let name = url::Url::parse(&platform)?.host_str().expect("host").to_string();

    // --- Mode off: no row, no identity, and no mint ever requested --------
    let (summary, _registry) = reconcile_once(&host.context(false)).await.context("reconcile")?;
    log.record(format!("mode-off summary={}", summary.to_json()));

    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        0,
        "with the mode off the daemon must not ask the platform to enroll this device at all; {}",
        log.context()
    );
    let after = host.load_registry();
    assert!(
        after.enrollments.iter().all(|row| !row.is_daemon_owned()),
        "with the mode off no auto row may exist; registry={:?}; {}",
        after.enrollments,
        log.context()
    );
    assert!(
        !host.paths.per_enrollment_dir(&name).exists(),
        "with the mode off no enrollment state may be staged for the signed-in server; {}",
        log.context()
    );
    assert!(
        summary.enrolled.is_empty() && summary.minted.is_empty(),
        "with the mode off nothing is enrolled or minted; summary={}; {}",
        summary.to_json(),
        log.context()
    );

    // --- …and everything else about being signed in still works ----------
    assert_eq!(
        host.sessions_raw(),
        sessions_before,
        "the platform session must survive the pass untouched — the mode withholds \
         capacity, it does not sign the user out; {}",
        log.context()
    );

    // Credential sync is gated on (session for this server) AND (initialized
    // vault), never on the enrollment row. Initialize a real vault next to the
    // session store and assert the gate still opens with the mode off.
    let credentials_dir = host.session_path.parent().expect("vault dir").parent().expect("creds");
    {
        let mut vault = ah_vault::Vault::open(credentials_dir.to_path_buf());
        vault
            .create_first_device("correct-horse-battery-staple", "fleet-reconcile-test-host")
            .expect("initialize vault");
    }
    let sync = ah_cli::daemon::vault_sync_startup::start_if_enrolled(
        credentials_dir,
        &ah_cli::daemon::vault_sync_startup::SyncTarget::new(platform.clone(), None),
    );
    assert!(
        sync.is_some(),
        "credential sync must still run with accept-remote-tasks off; {}",
        log.context()
    );
    if let Some(handle) = sync {
        handle.shutdown().await;
    }

    // --- Positive control: the same fixture with the mode ON does enroll --
    //
    // Without this, every assertion above would also pass against a reconciler
    // that is simply broken.
    let (summary, _registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!("mode-on summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "with the mode on the very same session must produce exactly one mint; {}",
        log.context()
    );
    let after = host.load_registry();
    let row = after.get(&name).unwrap_or_else(|| {
        panic!(
            "with the mode on an auto row must appear for the signed-in server; {}",
            log.context()
        )
    });
    assert_eq!(
        row.source,
        EnrollmentSource::Auto,
        "the row the daemon writes is daemon-owned; {}",
        log.context()
    );

    server.abort();
    Ok(())
}

// =============================================================================
// test_an_expired_svid_is_retired_when_its_replacement_is_minted
// =============================================================================

/// Write a real SVID for `name` with the given `notAfter`, where the production
/// connector keeps it, and the `bootstrap.json` the connector leaves behind
/// after a redeem: the authoritative tenant persisted and the token scrubbed.
///
/// A real certificate rather than placeholder bytes, because the reconciler
/// reads `notAfter` from it; placeholder bytes would be "unparseable", which
/// the reconciler also treats as unusable, and the test would then pass without
/// ever exercising expiry.
fn stage_redeemed_identity(host: &Host, name: &str, not_after: (i32, u8, u8)) {
    stage_issued_identity(
        &host.paths,
        name,
        &format!("exec-{name}"),
        (2020, 1, 1),
        not_after,
    );
}

/// The organization every staged identity in this file belongs to.
const TEST_ORG: &str = "org-fleet-reconcile-test";

/// [`stage_redeemed_identity`] for an explicit executor and validity window: a
/// real SVID (SPIFFE id SAN included, so the renewal path can read it) issued
/// to `executor_id`, and the redeemed `bootstrap.json` naming that executor.
fn stage_issued_identity(
    paths: &EnrollmentPaths,
    name: &str,
    executor_id: &str,
    not_before: (i32, u8, u8),
    not_after: (i32, u8, u8),
) {
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};

    let dir = paths.per_enrollment_dir(name).join(name);
    std::fs::create_dir_all(&dir).expect("create identity dir");
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, name);
    params.subject_alt_names.push(SanType::URI(
        format!("spiffe://agent-harbor.test/ah/executor/{executor_id}")
            .try_into()
            .expect("SPIFFE id is an IA5 string"),
    ));
    params.not_before = rcgen::date_time_ymd(not_before.0, not_before.1, not_before.2);
    params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
    let key = KeyPair::generate().expect("leaf key");
    let cert = params.self_signed(&key).expect("self-signed leaf");
    std::fs::write(dir.join("cert.pem"), cert.pem()).expect("write cert.pem");
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).expect("write key.pem");
    std::fs::write(dir.join("ca.pem"), cert.pem()).expect("write ca.pem");
    std::fs::write(
        paths.per_enrollment_dir(name).join("bootstrap.json"),
        json!({ "vm_id": executor_id, "org_id": TEST_ORG }).to_string(),
    )
    .expect("write redeemed bootstrap");
}

/// Executor-Enrollment.md §2.4.1 ("A service daemon renews its SVID") and
/// §2.4.2 step 3.
///
/// A daemon that was down longer than an SVID lifetime comes back to an
/// expired certificate. The reconciler must re-run the mint, and the
/// enrollment it leaves must be one the connector redeems: the connector
/// redeems a staged token only when no certificate is on disk, and otherwise
/// treats the stored identity as already redeemed. A fresh capability staged
/// beside the expired certificate is therefore never redeemed, and the
/// connector's token scrub then fails on every attempt for want of the tenant
/// only a redeem writes. That is the wedge observed on a real host
/// (issues/2026-11-02-an-auto-enrollment-whose-svid-expired-never-reconnects.org).
///
/// The positive control is the other half of §2.4.2 step 4: a certificate that
/// is still valid is reconnected with, so the pass neither mints nor touches it.
#[tokio::test]
async fn test_an_expired_svid_is_retired_when_its_replacement_is_minted() -> Result<()> {
    let log = TestLog::create("test_an_expired_svid_is_retired_when_its_replacement_is_minted");
    let host = Host::new();
    let (addr, counter, server) = start_mint_counter().await;
    let platform = format!("http://{addr}");
    host.write_sessions(&[&platform]);
    let name = url::Url::parse(&platform)?.host_str().expect("host").to_string();
    let identity = host.paths.per_enrollment_dir(&name).join(&name);
    let bootstrap = host.paths.per_enrollment_dir(&name).join("bootstrap.json");

    let mut registry = EnrollmentRegistry::default();
    registry.upsert(auto_row(&host.paths, &name, &platform));
    host.save_registry(&registry);

    // --- Positive control: a live SVID is kept and nothing is minted ------
    stage_redeemed_identity(&host, &name, (2400, 1, 1));
    let live_cert = host.identity_bytes(&name).expect("live certificate staged");
    let (summary, _registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!("live-SVID summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        0,
        "a still-valid SVID must be reconnected with, not minted over; {}",
        log.context()
    );
    assert_eq!(
        host.identity_bytes(&name).as_ref(),
        Some(&live_cert),
        "a still-valid SVID must be left exactly as it was; {}",
        log.context()
    );

    // --- An expired SVID: a mint, and nothing left that blocks its redeem --
    stage_redeemed_identity(&host, &name, (2021, 1, 1));
    let (summary, _registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!("expired-SVID summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "an expired SVID must make the pass re-run the self-enroll mint; summary={}; {}",
        summary.to_json(),
        log.context()
    );
    let staged: serde_json::Value = serde_json::from_slice(&std::fs::read(&bootstrap)?)?;
    log.record(format!(
        "bootstrap keys after the pass: {:?}",
        staged.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())
    ));
    assert!(
        staged
            .pointer("/enrollment/token")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "the replacement capability must be staged for the connector to redeem; {}",
        log.context()
    );
    assert!(
        !identity.join("cert.pem").exists(),
        "the expired certificate is still at {} beside the freshly staged capability, \
         so the connector will take it for an already-redeemed identity, skip the \
         redeem and never reconnect; {}",
        identity.display(),
        log.context()
    );
    assert!(
        !identity.join("key.pem").exists(),
        "the expired SVID's key must go with its certificate; {}",
        log.context()
    );
    let row = host.load_registry().get(&name).cloned().expect("auto row kept");
    assert_eq!(
        row.bootstrap_source.as_deref(),
        Some(bootstrap.as_path()),
        "the row must point the connector at the staged capability; {}",
        log.context()
    );

    // --- A redeemable capability already staged beside an expired SVID -----
    //
    // The state an earlier pass (or an older build) leaves when it minted over
    // an expired SVID without retiring it, and the daemon restarts while the
    // capability is still redeemable. The pass must not mint again (the staged
    // capability is good), and must not leave the SVID that blocks its redeem.
    stage_redeemed_identity(&host, &name, (2021, 1, 1));
    let exp = chrono::Utc::now().timestamp() + 600;
    let payload = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        json!({ "exp": exp }).to_string(),
    );
    let staged_token = format!("e30.{payload}.sig");
    std::fs::write(
        &bootstrap,
        json!({ "vm_id": format!("exec-{name}"), "enrollment": { "token": staged_token } })
            .to_string(),
    )?;
    let (summary, _registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!(
        "staged-beside-expired summary={}",
        summary.to_json()
    ));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "a still-redeemable staged capability must be used, not minted over; {}",
        log.context()
    );
    assert!(
        !identity.join("cert.pem").exists(),
        "the expired certificate is still beside the staged capability at {}, so the \
         connector will skip its redeem; {}",
        identity.display(),
        log.context()
    );
    let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(&bootstrap)?)?;
    assert_eq!(
        kept.pointer("/enrollment/token").and_then(serde_json::Value::as_str),
        Some(staged_token.as_str()),
        "the staged capability itself must be left for the connector to redeem; {}",
        log.context()
    );

    // --- The connector mid-redeem: a half-written SVID beside the token ----
    //
    // While the connector redeems, the identity directory holds temp files and
    // then the certificate before the key. The token is still staged. A pass
    // landing here must not delete anything: the server has already spent the
    // single-use token, so a destroyed SVID could not be redeemed again.
    std::fs::create_dir_all(&identity)?;
    std::fs::write(
        identity.join("cert.pem"),
        b"a certificate renamed into place\n",
    )?;
    std::fs::write(identity.join("key.pem.tmp"), b"a key not yet renamed\n")?;
    let (summary, _registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!("mid-redeem summary={}", summary.to_json()));
    assert!(
        identity.join("cert.pem").exists() && identity.join("key.pem.tmp").exists(),
        "a pass deleted the identity directory the connector is writing; {}",
        log.context()
    );
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "a pass during the connector's redeem must not mint; {}",
        log.context()
    );

    server.abort();
    Ok(())
}

// =============================================================================
// test_reconcile_and_enroll_install_do_not_tear_registry
// =============================================================================

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Fleet Connect M2 verification entry.
///
/// A concurrent reconciliation and `ah login --bootstrap-token-file` leave a well-formed
/// registry containing both rows, under the atomic lock-guarded upsert.
///
/// Both writers perform a read-modify-write of the whole file, so without the
/// shared lock the loser's row is simply absent from the file the winner wrote
/// — an outcome `save_atomic` alone cannot prevent, because each individual
/// write was perfectly atomic. The test runs the race repeatedly because a
/// missing lock loses the race only some of the time.
///
/// **Why the opportunistic race is not the whole test.** Running the two writers
/// concurrently and checking the result is necessary but not sufficient: a
/// reconciliation that takes no lock at all still passes it, because
/// `reconcile_once` finishes in milliseconds while `ah login --bootstrap-token-file` is a
/// process spawn, so the two read-modify-write windows never actually overlap.
/// (Measured: with the reconciler's lock deleted, twelve rounds still passed.)
/// The first phase below is therefore a *deterministic* serialization check —
/// the lock is held by the test, and each writer is required to wait for it —
/// and the opportunistic rounds follow as a second, weaker signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_reconcile_and_enroll_install_do_not_tear_registry() -> Result<()> {
    let log = TestLog::create("test_reconcile_and_enroll_install_do_not_tear_registry");
    const ROUNDS: usize = 12;

    // --- Phase 1: both writers genuinely block on the shared lock ----------
    //
    // `RegistryLock` is a whole-file advisory lock, so a writer that honours it
    // cannot make progress while someone else holds it. Asserting that each
    // writer is *still running* after the grace window, and then completes once
    // the lock is dropped, is what makes "serialized with the existing
    // enrollments.toml lock" a measured fact rather than an inspected one.
    const GRACE: Duration = Duration::from_millis(750);

    for (who, blocked) in [
        ("reconcile_once", true),
        ("ah login --bootstrap-token-file", true),
    ] {
        let host = Host::new();
        let (addr, _counter, server) = start_mint_counter().await;
        let platform = format!("http://{addr}");
        host.write_sessions(&[&platform]);

        // Stand in for the other writer's critical section.
        let guard = RegistryLock::acquire(&host.registry_path())
            .context("acquire the registry lock as the competing writer")?;

        let ctx = host.context(true);
        let state_dir = host.paths.state_dir.clone();
        let control_socket = host.paths.control_socket.clone();
        let is_reconcile = who == "reconcile_once";
        let writer = tokio::spawn(async move {
            if is_reconcile {
                reconcile_once(&ctx).await.map(|_| ()).map_err(|err| format!("{err:#}"))
            } else {
                tokio::task::spawn_blocking(move || {
                    std::process::Command::new(ah_bin())
                        .arg("login")
                        .arg("--state-dir")
                        .arg(&state_dir)
                        .arg("--control-socket")
                        .arg(&control_socket)
                        // Nothing listens there; the login only has to reach
                        // the registry lock. A server off this host would be
                        // refused before it (Self-Hosted-Fleet.md §"Under a
                        // test run").
                        .arg("--server")
                        .arg("https://127.0.0.1:9")
                        .arg("--enrollment")
                        .arg("phase1-operator")
                        .args(["--identity-provider", "spiffe"])
                        .reliable_output()
                        .map(|_| ())
                        .map_err(|err| err.to_string())
                })
                .await
                .unwrap_or_else(|err| Err(err.to_string()))
            }
        });

        tokio::time::sleep(GRACE).await;
        assert_eq!(
            !writer.is_finished(),
            blocked,
            "{who} must still be waiting on the enrollment-registry lock after \
             {GRACE:?} — without that wait the two writers' read-modify-write \
             cycles can interleave and lose a row; {}",
            log.context()
        );

        drop(guard);
        let finished = tokio::time::timeout(Duration::from_secs(60), writer)
            .await
            .with_context(|| {
                format!(
                    "{who} must complete once the registry lock is released; {}",
                    log.context()
                )
            })?
            .context("join the lock-contending writer")?;
        finished.map_err(|err| anyhow::anyhow!("{who} failed after the lock released: {err}"))?;
        log.record(format!("phase1 {who}: blocked on the lock, then completed"));

        server.abort();
    }

    // --- Phase 2: the opportunistic race, repeated -------------------------

    for round in 0..ROUNDS {
        let host = Host::new();
        let (addr, _counter, server) = start_mint_counter().await;
        let platform = format!("http://{addr}");
        host.write_sessions(&[&platform]);
        let auto_name = url::Url::parse(&platform)?.host_str().expect("host").to_string();
        let operator_name = format!("operator-{round}");

        let ctx = host.context(true);
        let reconcile = tokio::spawn(async move { reconcile_once(&ctx).await.map(|(s, _)| s) });

        let state_dir = host.paths.state_dir.clone();
        let control_socket = host.paths.control_socket.clone();
        let operator_for_child = operator_name.clone();
        let install = tokio::task::spawn_blocking(move || {
            std::process::Command::new(ah_bin())
                .arg("login")
                .arg("--state-dir")
                .arg(&state_dir)
                .arg("--control-socket")
                .arg(&control_socket)
                // On loopback, as in phase 1: a server off this host is
                // refused under a test run; the login never contacts it.
                .arg("--server")
                .arg("https://127.0.0.1:9")
                .arg("--enrollment")
                .arg(&operator_for_child)
                .args(["--identity-provider", "spiffe"])
                .reliable_output()
        });

        let reconcile_summary = reconcile.await.context("join reconcile task")??;
        let install_output = install.await.context("join install task")??;
        log.record(format!(
            "round={round} reconcile={} install_status={:?} install_stderr={}",
            reconcile_summary.to_json(),
            install_output.status.code(),
            String::from_utf8_lossy(&install_output.stderr)
        ));
        assert!(
            install_output.status.success(),
            "round {round}: ah login --bootstrap-token-file must succeed; {}",
            log.context()
        );

        // Well-formed: the file still parses through the real loader, which
        // rejects a truncated or interleaved write.
        let after =
            EnrollmentRegistry::load_or_default(&host.registry_path()).with_context(|| {
                format!(
                    "round {round}: the registry must still parse; {}",
                    log.context()
                )
            })?;

        let operator = after.get(&operator_name).unwrap_or_else(|| {
            panic!(
                "round {round}: the operator row `ah login --bootstrap-token-file` wrote must survive the \
                 concurrent reconciliation; rows={:?}; {}",
                after.enrollments.iter().map(|r| &r.name).collect::<Vec<_>>(),
                log.context()
            )
        });
        assert_eq!(
            operator.source,
            EnrollmentSource::Operator,
            "round {round}: the installed row keeps its operator provenance; {}",
            log.context()
        );

        let auto = after.get(&auto_name).unwrap_or_else(|| {
            panic!(
                "round {round}: the auto row reconciliation wrote must survive the concurrent \
                 `ah login --bootstrap-token-file`; rows={:?}; {}",
                after.enrollments.iter().map(|r| &r.name).collect::<Vec<_>>(),
                log.context()
            )
        });
        assert_eq!(
            auto.source,
            EnrollmentSource::Auto,
            "round {round}: the reconciled row keeps its daemon provenance; {}",
            log.context()
        );

        server.abort();
    }
    Ok(())
}

// =============================================================================
// Two sign-ins to one hub (issues/2026-11-14-two-sign-ins-to-one-hub-hold-one-executor-identity-and-the-stale-row-hammers-the-hub-with-an-expired-svid.org)
// =============================================================================

/// The fleet URL every mint in this file answers with: one hub.
const SHARED_FLEET_URL: &str = "https://fleet.example:4433";

/// The executor id the hub derives for this device. Both URLs reach one hub,
/// so both sessions' mints land on it (Executor-Enrollment.md §2.4.1).
const HUB_EXECUTOR: &str = "byo-0123456789abcdef-device";

/// Stand-in connector for the duplicate tests: records which enrollments the
/// pool was asked to run and never connects.
///
/// The QUIC transport is not what these tests are about. The question is which
/// rows the reconciler hands the pool, and a real access point would only add
/// a gateway whose lease ping-pong the test would then have to time.
#[derive(Default)]
struct NeverConnects {
    dials: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::Connector for NeverConnects {
    async fn connect(&self, entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        self.dials.lock().expect("dials lock").push(entry.name.clone());
        anyhow::bail!("this test's connector never connects")
    }
}

fn pool_for_tests(
    connector: Arc<dyn ah_cli::server::enrollment_pool::Connector>,
) -> Arc<ah_cli::server::enrollment_pool::EnrollmentPool> {
    use ah_cli::server::enrollment_pool::{
        BackoffPolicy, EnrollmentPool, HeartbeatPolicy, PoolConfig,
    };
    Arc::new(EnrollmentPool::new(
        PoolConfig::new(connector)
            .with_backoff(BackoffPolicy::tight_for_tests())
            .with_heartbeat(HeartbeatPolicy::tight_for_tests())
            .with_remint_backoff(BackoffPolicy::tight_for_tests()),
    ))
}

async fn pool_rows(pool: &ah_cli::server::enrollment_pool::EnrollmentPool) -> Vec<String> {
    let mut names: Vec<String> = pool.list().await.into_iter().map(|(name, _)| name).collect();
    names.sort();
    names
}

/// An auto row for `server` that holds (or will hold) the hub's executor.
fn hub_row(host: &Host, server: &str) -> EnrollmentEntry {
    let name = ah_cli::enroll::derive_name_from_server(server).expect("server name");
    let mut row = auto_row(&host.paths, &name, server);
    row.fleet_url = Some(SHARED_FLEET_URL.to_string());
    row
}

/// Executor-Enrollment.md §2.4.4 (one auto row per hub executor) and
/// Identity-Lifetimes.md §2 rule 4.
///
/// The host the hub's log pointed at: the hub was renamed, the user signed in
/// again under the new name, and the session for the old name stayed. Both
/// rows hold the hub's one executor for this device. The old row's one-hour
/// SVID expired and is superseded by the new row's unbounded one, so it can be
/// neither renewed nor presented. Before the fix every pass re-minted it, which
/// supersedes the live row in turn, and the pool ran both.
///
/// The pass must leave exactly one live row, the one holding the newest
/// issuance; park the other with a diagnostic naming the row it duplicates and
/// the command that removes it; and, on every later pass, still mint nothing
/// for it. Once the live row's session is gone the parked row is the hub's only
/// holder again and enrolls as usual, which is the positive control: it shows
/// the parking, not a broken mint path, is what kept the count at zero.
#[tokio::test(flavor = "multi_thread")]
async fn test_two_sessions_for_one_hub_converge_to_one_live_row() -> Result<()> {
    let log = TestLog::create("test_two_sessions_for_one_hub_converge_to_one_live_row");
    let host = Host::new();
    let (addr, counter, server) = start_mint_server(Some(HUB_EXECUTOR)).await;
    let stale = format!("http://localhost:{}", addr.port());
    let current = format!("http://127.0.0.1:{}", addr.port());
    host.write_sessions(&[&stale, &current]);

    let mut registry = EnrollmentRegistry::default();
    let stale_row = hub_row(&host, &stale);
    let current_row = hub_row(&host, &current);
    registry.upsert(stale_row.clone());
    registry.upsert(current_row.clone());
    host.save_registry(&registry);
    stage_issued_identity(
        &host.paths,
        &stale_row.name,
        HUB_EXECUTOR,
        (2026, 11, 3),
        (2026, 11, 4),
    );
    stage_issued_identity(
        &host.paths,
        &current_row.name,
        HUB_EXECUTOR,
        (2026, 11, 10),
        (9999, 12, 31),
    );
    let stale_cert = host.identity_bytes(&stale_row.name).expect("stale cert staged");

    let connector = Arc::new(NeverConnects::default());
    let pool = pool_for_tests(connector.clone());
    let ctx = host.context(true);

    for pass in 1..=2 {
        let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
        log.record(format!("pass {pass}: summary={}", summary.to_json()));
        assert_eq!(
            counter.mints.load(Ordering::SeqCst),
            0,
            "pass {pass} minted for a row whose executor another row already holds; the new \
             SVID would supersede the live row's; summary={}; {}",
            summary.to_json(),
            log.context()
        );
        assert_eq!(
            pool_rows(&pool).await,
            vec![current_row.name.clone()],
            "pass {pass}: the pool must run only the row holding the newest issuance; {}",
            log.context()
        );
        let after = host.load_registry();
        let parked = after.get(&stale_row.name).expect("the parked row is kept");
        let error = parked.last_error.clone().unwrap_or_default();
        log.record(format!("pass {pass}: parked row last-error={error}"));
        for needle in [
            "duplicate".to_string(),
            format!("'{}'", current_row.name),
            format!("ah logout --server {stale}"),
        ] {
            assert!(
                error.contains(&needle),
                "pass {pass}: the parked row's last-error must contain {needle:?} so \
                 `ah login status` explains it; got {error:?}; {}",
                log.context()
            );
        }
        assert_eq!(
            after.get(&current_row.name).and_then(|row| row.last_error.clone()),
            None,
            "pass {pass}: the live row carries no error; {}",
            log.context()
        );
        assert_eq!(
            host.identity_bytes(&stale_row.name).as_ref(),
            Some(&stale_cert),
            "pass {pass}: parking keeps the row's identity material as it was; {}",
            log.context()
        );
    }

    // Positive control: sign out of the current name and the parked row is the
    // hub's only holder again, so the pass enrolls it (its SVID expired: a mint).
    host.write_sessions(&[&stale]);
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("after logout: summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "with its duplicate gone the row must enroll as usual; summary={}; {}",
        summary.to_json(),
        log.context()
    );
    assert_eq!(
        pool_rows(&pool).await,
        vec![stale_row.name.clone()],
        "with its duplicate gone the row must be run; {}",
        log.context()
    );
    assert_eq!(
        host.load_registry().get(&stale_row.name).and_then(|row| row.last_error.clone()),
        None,
        "the duplicate diagnostic must clear once the row is the only holder; {}",
        log.context()
    );

    pool.shutdown().await;
    server.abort();
    Ok(())
}

/// The way two rows come to hold one executor: a second sign-in to a hub this
/// host is already enrolled with, under another URL. Its mint names the
/// executor the existing row holds, and from then on the newest issuance is the
/// new row's. The old row is parked in the same pass, before the pool can run
/// both; no later pass mints for it, including once the new row has redeemed
/// its capability. Two sign-ins that both mint in their first pass converge the
/// same way: one runs, the other's unredeemed capability is withdrawn so it
/// cannot outrank the redeemed one later.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_second_sign_in_to_one_hub_parks_the_older_row_without_reminting_it() -> Result<()> {
    let log = TestLog::create(
        "test_a_second_sign_in_to_one_hub_parks_the_older_row_without_reminting_it",
    );
    let host = Host::new();
    let (addr, counter, server) = start_mint_server(Some(HUB_EXECUTOR)).await;
    let first = format!("http://localhost:{}", addr.port());
    let second = format!("http://127.0.0.1:{}", addr.port());
    let first_name = ah_cli::enroll::derive_name_from_server(&first)?;
    let second_name = ah_cli::enroll::derive_name_from_server(&second)?;

    // Enrolled under the first URL, with an unbounded SVID.
    let mut registry = EnrollmentRegistry::default();
    registry.upsert(hub_row(&host, &first));
    host.save_registry(&registry);
    stage_issued_identity(
        &host.paths,
        &first_name,
        HUB_EXECUTOR,
        (2026, 11, 3),
        (9999, 12, 31),
    );

    let connector = Arc::new(NeverConnects::default());
    let pool = pool_for_tests(connector.clone());
    let ctx = host.context(true);

    // `ah login` under the second URL.
    host.write_sessions(&[&first, &second]);
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("sign-in pass: summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "the new sign-in mints once; {}",
        log.context()
    );
    assert_eq!(
        pool_rows(&pool).await,
        vec![second_name.clone()],
        "the pool must not run both holders of one executor; {}",
        log.context()
    );

    // A later pass, then the new row's redemption (its SVID is now the newest
    // issuance and its token is spent), then another pass.
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("second pass: summary={}", summary.to_json()));
    let today = chrono::Utc::now().date_naive();
    use chrono::Datelike as _;
    stage_issued_identity(
        &host.paths,
        &second_name,
        HUB_EXECUTOR,
        (today.year(), today.month() as u8, today.day() as u8),
        (9999, 12, 31),
    );
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("after redemption: summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        1,
        "no later pass may mint for the parked row; {}",
        log.context()
    );
    assert_eq!(
        pool_rows(&pool).await,
        vec![second_name.clone()],
        "the redeemed new row stays the live one; {}",
        log.context()
    );
    let error = host
        .load_registry()
        .get(&first_name)
        .and_then(|row| row.last_error.clone())
        .unwrap_or_default();
    assert!(
        error.contains(&format!("ah logout --server {first}")),
        "the parked row names its remedy; got {error:?}; {}",
        log.context()
    );
    pool.shutdown().await;

    // --- Both sign-ins new: two mints in one pass, then one live row ------
    let fresh = Host::new();
    fresh.write_sessions(&[&first, &second]);
    let connector = Arc::new(NeverConnects::default());
    let pool = pool_for_tests(connector.clone());
    let ctx = fresh.context(true);
    let before = counter.mints.load(Ordering::SeqCst);
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("fresh pass 1: summary={}", summary.to_json()));
    let live = pool_rows(&pool).await;
    assert_eq!(
        live.len(),
        1,
        "two first enrollments of one executor must leave one live row, got {live:?}; {}",
        log.context()
    );
    let summary = ah_cli::fleet::reconcile_and_apply(&ctx, Some(&pool)).await?;
    log.record(format!("fresh pass 2: summary={}", summary.to_json()));
    assert_eq!(
        counter.mints.load(Ordering::SeqCst),
        before + 2,
        "the second pass must not mint again; {}",
        log.context()
    );
    assert_eq!(
        pool_rows(&pool).await,
        live,
        "the live row must not change between passes; {}",
        log.context()
    );

    pool.shutdown().await;
    server.abort();
    Ok(())
}

// =============================================================================
// A refused or impossible SVID renewal does not become a reconnect loop
// =============================================================================

/// A stand-in for the hub's `POST /api/v1/executors/enroll` that answers every
/// SVID renewal with `status` and records each proof's `signed_at`. Mocked
/// because the
/// behaviour under test is the enrollment's reaction to the answer, and the
/// real hub's reasons for a `401 renewal_refused` (a superseded serial) are
/// covered by `hosted_an_expired_superseded_svid_renews_nothing`.
async fn start_renewal_refuser(
    status: axum::http::StatusCode,
) -> (
    SocketAddr,
    Arc<std::sync::Mutex<Vec<i64>>>,
    tokio::task::JoinHandle<()>,
) {
    let renewals = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = renewals.clone();
    let app = Router::new().route(
        "/api/v1/executors/enroll",
        post(move |Json(body): Json<serde_json::Value>| {
            let recorded = recorded.clone();
            async move {
                let signed_at = body["proof"]["signed_at"].as_i64().unwrap_or(i64::MIN);
                recorded.lock().expect("renewals lock").push(signed_at);
                (
                    status,
                    Json(json!({ "error": "renewal_refused", "detail": "the SVID renewal was refused" })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind renewal");
    let addr = listener.local_addr().expect("renewal addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, renewals, handle)
}

/// Re-mint stand-in that counts and always fails transiently, so the episode
/// keeps going under its own rate limit for the whole observation window.
#[derive(Default)]
struct CountingRemint {
    remints: AtomicUsize,
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::RevocationRecovery for CountingRemint {
    async fn remint(
        &self,
        _entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, ah_cli::server::enrollment_pool::RemintRefusal> {
        self.remints.fetch_add(1, Ordering::SeqCst);
        Err(ah_cli::server::enrollment_pool::RemintRefusal::Transient(
            anyhow::anyhow!("the self-enroll server cannot be resolved"),
        ))
    }
}

/// Run one enrollment holding an expired SVID against a hub that answers its
/// renewal with `status`, for `window`, and report what it did.
async fn run_expired_enrollment(
    status: axum::http::StatusCode,
    recovery: Option<Arc<CountingRemint>>,
    window: Duration,
) -> Result<(
    Vec<i64>,
    Vec<String>,
    ah_cli::server::enrollment_pool::EnrollmentRuntimeStatus,
)> {
    use ah_cli::server::enrollment_pool::{
        BackoffPolicy, EnrollmentPool, HeartbeatPolicy, PoolConfig,
    };
    let host = Host::new();
    let (addr, renewals, server) = start_renewal_refuser(status).await;
    let remote = format!("http://127.0.0.1:{}", addr.port());
    let row = hub_row(&host, &remote);
    stage_issued_identity(
        &host.paths,
        &row.name,
        HUB_EXECUTOR,
        (2026, 11, 3),
        (2026, 11, 4),
    );
    let mut registry = EnrollmentRegistry::default();
    registry.upsert(row.clone());

    let connector = Arc::new(NeverConnects::default());
    let mut config = PoolConfig::new(connector.clone())
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests())
        .with_remint_backoff(BackoffPolicy::tight_for_tests());
    if let Some(recovery) = recovery {
        config = config.with_revocation_recovery(recovery);
    }
    let pool = EnrollmentPool::new(config);
    pool.start(&registry).await;
    tokio::time::sleep(window).await;
    let handle = pool
        .list()
        .await
        .into_iter()
        .find(|(name, _)| *name == row.name)
        .map(|(_, handle)| handle)
        .context("the enrollment is in the pool")?;
    let status = handle.current_status().await;
    pool.shutdown().await;
    server.abort();
    let dials = connector.dials.lock().expect("dials lock").clone();
    let renewals = renewals.lock().expect("renewals lock").clone();
    Ok((renewals, dials, status))
}

/// Identity-Lifetimes.md §2 rule 4: "the key of an expired, superseded
/// certificate renews nothing". The hub's answer to such a renewal is final
/// for that serial, so the enrollment must neither ask again nor present the
/// certificate (the hub's TLS refuses it as expired). Before the fix it did
/// both before every reconnect attempt: the hub logged a refused renewal and a
/// refused handshake about once a second per stale row.
///
/// With a re-mint recovery (the per-user daemon's auto rows) the refusal is
/// final for the serial: the episode re-mints under its own rate limit and
/// never renews or redials the dead serial. Without one (an operator row) the
/// enrollment still never presents the expired certificate, but it does not
/// end either: rule 4 keeps an expired, unrevoked identity non-terminal, and
/// the same refusal answers a client clock outside the proof's freshness
/// window, which the operator can fix. It backs off and asks again.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_refused_svid_renewal_is_final_for_that_serial() -> Result<()> {
    let log = TestLog::create("test_a_refused_svid_renewal_is_final_for_that_serial");
    let window = Duration::from_millis(3000);

    let (renewals, dials, status) =
        run_expired_enrollment(axum::http::StatusCode::UNAUTHORIZED, None, window).await?;
    log.record(format!(
        "no recovery: renewals={renewals:?} dials={dials:?} status={status:?}"
    ));
    assert!(
        renewals.len() >= 2,
        "without a re-mint the enrollment keeps asking at its backoff, not ending; \
         renewals={renewals:?}; {}",
        log.context()
    );
    assert!(
        dials.is_empty(),
        "an expired SVID whose renewal was refused must not be presented; dials={dials:?}; {}",
        log.context()
    );
    assert!(
        !status.svid_revoked
            && status.last_error.as_deref().is_some_and(|error| error.contains("renewal")),
        "the refusal must be recorded on the status surface, not as a revocation; \
         status={status:?}; {}",
        log.context()
    );

    let recovery = Arc::new(CountingRemint::default());
    let (renewals, dials, status) = run_expired_enrollment(
        axum::http::StatusCode::UNAUTHORIZED,
        Some(recovery.clone()),
        window,
    )
    .await?;
    let remints = recovery.remints.load(Ordering::SeqCst);
    log.record(format!(
        "with recovery: renewals={renewals:?} dials={dials:?} remints={remints} status={status:?}"
    ));
    assert_eq!(
        renewals.len(),
        1,
        "the recovering pool must not renew the refused serial again; renewals={renewals:?}; {}",
        log.context()
    );
    assert!(
        dials.is_empty(),
        "the recovering pool re-mints instead of presenting the refused SVID; dials={dials:?}; {}",
        log.context()
    );
    assert!(
        remints >= 1,
        "the recovering pool must answer the refusal with a re-mint; {}",
        log.context()
    );
    Ok(())
}

/// Identity-Lifetimes.md §2 rule 3 renews an expired SVID before every
/// reconnect. When that renewal cannot run (the hub's REST name does not
/// resolve, or it answers 5xx) the certificate is still expired, and the hub's
/// TLS refuses it: dialing is pointless, and because TLS 1.3 reports the client
/// certificate's rejection only after the client's side of the handshake is
/// done, the failure looked like a dropped `Hello` and was redialled at the
/// first backoff step, about once a second, forever. The enrollment must not
/// dial, and must walk the reconnect schedule.
///
/// Each retry must also sign its proof in a later second than the last: the
/// hub spends a proof under its whole-second `signed_at` before it rotates the
/// SVID, so a retry after a 5xx signed within the same second is refused as a
/// replay with the `renewal_refused` a superseded serial gets, which a
/// re-minting pool would read as final.
#[tokio::test(flavor = "multi_thread")]
async fn test_an_expired_svid_that_cannot_be_renewed_is_not_presented() -> Result<()> {
    let log = TestLog::create("test_an_expired_svid_that_cannot_be_renewed_is_not_presented");
    let (renewals, dials, status) = run_expired_enrollment(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        None,
        Duration::from_millis(4500),
    )
    .await?;
    log.record(format!(
        "renewals={renewals:?} dials={dials:?} status={status:?}"
    ));
    assert!(
        renewals.len() >= 2,
        "a transient renewal failure is retried; renewals={renewals:?}; {}",
        log.context()
    );
    assert!(
        renewals.windows(2).all(|pair| pair[0] < pair[1]),
        "every retry must sign its proof in a later second; signed_at={renewals:?}; {}",
        log.context()
    );
    assert!(
        dials.is_empty(),
        "an expired SVID that could not be renewed must not be presented; dials={dials:?}; {}",
        log.context()
    );
    let trace = &status.backoff_trace;
    assert!(
        trace.len() >= 3 && trace.windows(2).take(2).all(|pair| pair[0] < pair[1]),
        "the retries must walk the reconnect schedule, not repeat its first step; \
         trace={trace:?}; {}",
        log.context()
    );
    assert!(
        status.last_error.as_deref().is_some_and(|error| error.contains("expired")),
        "the status must say the SVID expired and could not be renewed; status={status:?}; {}",
        log.context()
    );
    Ok(())
}

/// Every path this file hands to the reconciler must be inside a temp dir.
/// A regression here would have a test writing into the developer's own
/// enrollment registry, which is both destructive and invisible.
#[test]
fn fixture_paths_are_isolated() {
    let host = Host::new();
    for path in [
        host.paths.state_dir.as_path(),
        host.session_path.as_path(),
        host.registry_path().as_path(),
    ] {
        assert!(
            path.starts_with(std::env::temp_dir())
                || path.starts_with(Path::new("/private/var"))
                || path.starts_with(Path::new("/var")),
            "fixture path {} escapes the temp directory",
            path.display()
        );
    }
}

// =============================================================================
// A device whose enrollment is held elsewhere (Executor-Enrollment.md §2.4.2)
// =============================================================================

/// A stand-in for the self-enroll route of a hub that already holds a live
/// enrollment of this device: every mint is answered `409
/// enrollment_already_active` naming `executor_id`, and counted.
async fn start_held_server(
    executor_id: &str,
) -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let mints: Arc<AtomicUsize> = Arc::default();
    let executor_id = executor_id.to_string();
    let counted = Arc::clone(&mints);
    let app = Router::new().route(
        "/api/v1/executors/self-enroll",
        post(move || {
            let counted = Arc::clone(&counted);
            let executor_id = executor_id.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::CONFLICT,
                    Json(json!({
                        "error": "enrollment_already_active",
                        "detail": "an enrollment of this device is active",
                        "executor_id": executor_id,
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind held server");
    let addr = listener.local_addr().expect("held server addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, mints, handle)
}

/// The fleet's loop (OBS-M16, 2026-12-01: 1,358 self-enroll requests in 3 h,
/// every one `409 enrollment_already_active`): a pass that is refused because
/// another identity of this device holds the enrollment records the executor
/// and the remedy on the row, and later passes of the same daemon do not ask
/// the hub again. A sign-in (a newer session store) re-arms it.
#[tokio::test]
async fn test_enrollment_already_active_is_not_minted_again_until_rearmed() -> Result<()> {
    let log = TestLog::create("test_enrollment_already_active_is_not_minted_again_until_rearmed");
    let host = Host::new();
    let (addr, mints, server) = start_held_server("exec-held-1").await;
    let platform = format!("http://{addr}");
    host.write_sessions(&[&platform]);
    let name = url::Url::parse(&platform)?.host_str().expect("host").to_string();

    let (summary, registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
    log.record(format!("first pass: {}", summary.to_json()));
    assert_eq!(
        mints.load(Ordering::SeqCst),
        1,
        "the first pass asks; {}",
        log.context()
    );
    let error = registry.get(&name).and_then(|row| row.last_error.clone()).unwrap_or_default();
    assert!(
        error.contains("exec-held-1") && error.contains("revoke"),
        "the row names the executor that holds the device and the remedy: {error}; {}",
        log.context()
    );

    for pass in 2..=4 {
        let (summary, registry) = reconcile_once(&host.context(true)).await.context("reconcile")?;
        log.record(format!("pass {pass}: {}", summary.to_json()));
        assert_eq!(
            mints.load(Ordering::SeqCst),
            1,
            "pass {pass} asked the hub again for a refusal that cannot change; {}",
            log.context()
        );
        let error = registry.get(&name).and_then(|row| row.last_error.clone()).unwrap_or_default();
        assert!(
            error.contains("exec-held-1"),
            "pass {pass} keeps the remedy: {error}"
        );
    }

    // A sign-in rewrites the session store: the next pass tries again.
    std::thread::sleep(std::time::Duration::from_millis(20));
    host.write_sessions(&[&platform]);
    reconcile_once(&host.context(true)).await.context("reconcile")?;
    assert_eq!(
        mints.load(Ordering::SeqCst),
        2,
        "a sign-in re-arms the mint; {}",
        log.context()
    );
    server.abort();
    Ok(())
}
