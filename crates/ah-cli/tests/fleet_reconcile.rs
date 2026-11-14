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
}

async fn start_mint_counter() -> (SocketAddr, MintCounter, tokio::task::JoinHandle<()>) {
    let state = MintCounter::default();
    let app = Router::new()
        .route(
            "/api/v1/executors/self-enroll",
            post(|State(state): State<MintCounter>| async move {
                let n = state.mints.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "executor_id": format!("exec-{n}"),
                    "bootstrap_token": format!("token-{n}"),
                    "expires_at_unix": chrono::Utc::now().timestamp() + 600,
                    "fleet_url": "https://fleet.example:4433",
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
    let sync = ah_cli::daemon::vault_sync_startup::start_if_enrolled(credentials_dir, &platform);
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
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};

    let dir = host.paths.per_enrollment_dir(name).join(name);
    std::fs::create_dir_all(&dir).expect("create identity dir");
    let (year, month, day) = not_after;
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, name);
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(year, month, day);
    let key = KeyPair::generate().expect("leaf key");
    let cert = params.self_signed(&key).expect("self-signed leaf");
    std::fs::write(dir.join("cert.pem"), cert.pem()).expect("write cert.pem");
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).expect("write key.pem");
    std::fs::write(dir.join("ca.pem"), cert.pem()).expect("write ca.pem");
    std::fs::write(
        host.paths.per_enrollment_dir(name).join("bootstrap.json"),
        json!({ "vm_id": format!("exec-{name}"), "org_id": "org-fleet-reconcile-test" })
            .to_string(),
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
                        .arg("--server")
                        .arg("https://operator.example")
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
                .arg("--server")
                .arg("https://operator.example")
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
