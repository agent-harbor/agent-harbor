// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code prints progress diagnostics into its own log file.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Fleet Connect M3's lower-layer verification entries.
//!
//! * `test_revocation_of_one_enrollment_spares_the_others`
//! * `test_enroll_install_promotes_auto_row_in_place`
//! * `test_remint_is_rate_limited_after_repeated_revocation`
//!
//! plus one regression test that belongs with them,
//! `test_a_failed_handshake_does_not_reset_the_mint_rate_limit`.
//!
//! The first and third drive a real [`EnrollmentPool`] over real mTLS QUIC
//! against the shared mock access point, because the behaviour under test is
//! the *supervisor's*: what one enrollment's task does to its siblings, and how
//! often it is willing to ask the mint for a new identity. The second drives the
//! real `ah enroll install` binary and the real reconciliation pass, because
//! promotion is a registry decision and §2.4.4's "immune to subsequent
//! reconciliation" is a claim about the pass, not about the CLI.
//!
//! The end-to-end entry (real server, real daemon, real mint, real revocation)
//! is `fleet_connect_m3_e2e.rs`.
//!
//! [`EnrollmentPool`]: ah_cli::server::enrollment_pool::EnrollmentPool

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::enroll::paths::EnrollmentPaths;
use ah_cli::fleet::{FleetContext, reconcile_once};
use ah_cli::server::enrollment_pool::{
    BackoffPolicy, EnrollmentPool, RevocationRecovery, RuntimeState,
};
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, IdentityProviderKind,
};
use anyhow::{Context, Result};
use tokio::sync::Mutex;

#[path = "common/mock_fleet_access_point.rs"]
mod mock_fleet_access_point;
use mock_fleet_access_point::{
    MockAccessPoint, TestConnector, TestSvidBlob, entry, generate_test_ca, issue_leaf, pool_config,
    registry_with, wait_until,
};

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Per-test log file. On success nothing is printed; a failing assertion quotes
/// the path and size so the full detail is one `cat` away without flooding a
/// context window (`docs/contributors/Designing-Automated-Tests.md`).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("fleet-connect-m3");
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

// =============================================================================
// test_revocation_of_one_enrollment_spares_the_others
// =============================================================================

/// Fleet Connect M3 verification entry.
///
/// A revoked auto enrollment goes terminal while the same daemon's second
/// enrollment keeps its connection and its running session.
///
/// This is Executor-Enrollment.md §6.7.1's scoping rule, and the reason it is
/// spelled out there is a concrete failure: "a Staging cluster reaping a slept
/// executor must not kill the same laptop's live Prod connection". So the test
/// is built to be able to see that failure. Both enrollments run in **one**
/// pool — one daemon process, §2.2's multiplexer — against **one** access point
/// that refuses exactly one of the two identities, and only the refused one's
/// connection is dropped. A sibling that reconnected would look identical to a
/// sibling that survived if the endpoint had been closed wholesale, so it is
/// not: the mock closes a single named executor's connection and the sibling's
/// `Hello` count is asserted never to move.
#[tokio::test(flavor = "multi_thread")]
async fn test_revocation_of_one_enrollment_spares_the_others() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_revocation_of_one_enrollment_spares_the_others");

    const REVOKED: &str = "staging";
    const SPARED: &str = "prod";

    let ca = generate_test_ca();
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    for name in [REVOKED, SPARED] {
        let (cert_der, key_der) = issue_leaf(
            &ca,
            &format!("spiffe://example.org/ah/executor/{name}"),
            &[],
            true,
        )?;
        connector
            .insert(
                name,
                TestSvidBlob {
                    cert_der,
                    key_der,
                    target: server.addr(),
                },
            )
            .await;
    }

    // No `RevocationRecovery` is installed, which is the operator-installed
    // enrollment daemon's configuration and the case §6.7.1 describes verbatim:
    // "mark that enrollment `Revoked`, surface it in status, and leave the rest
    // untouched". The recovering configuration is what
    // `test_remint_is_rate_limited_after_repeated_revocation` and the e2e entry
    // cover.
    let pool = Arc::new(EnrollmentPool::new(pool_config(connector.clone())));
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![
        entry(REVOKED, &remote),
        entry(SPARED, &remote),
    ]))
    .await;

    let handles = pool.handles();
    for name in [REVOKED, SPARED] {
        assert!(
            wait_until(Duration::from_secs(10), || {
                let handles = handles.clone();
                async move {
                    let map = handles.read().await;
                    match map.get(name) {
                        Some(h) => {
                            matches!(h.current_status().await.state, RuntimeState::Available)
                        }
                        None => false,
                    }
                }
            })
            .await,
            "{name} must be connected before the revocation, or nothing below proves \
             anything; {}",
            log.context()
        );
        // …and wait for the ACCESS POINT to have answered its `Hello`, which is
        // a strictly later event: the supervisor publishes `Available` the
        // moment `connect` returns, before `drive_connection` has sent anything.
        // Reading the mock's per-executor counters off the back of `Available`
        // alone is a race — an observed one, which is why this wait exists.
        assert!(
            wait_until(Duration::from_secs(10), || {
                let server = &server;
                async move { server.observations(name).await.hellos >= 1 }
            })
            .await,
            "the access point must have answered {name}'s Hello before the revocation; {}",
            log.context()
        );
    }

    // The sibling's running session. `EnrollmentActivity::open_sessions` is how
    // this codebase represents "a session is multiplexed over this enrollment",
    // and — load-bearing for this test — `EnrollmentPool::tear_down` DELETES the
    // whole activity row. So "the row is still there and still reports an open
    // session" is a real assertion about the sibling's task not having been torn
    // down, not a counter nobody would have touched.
    {
        let activity = pool.activity();
        let map = activity.read().await;
        let row = map.get(SPARED).context("the spared enrollment has an activity row")?;
        row.lock().await.open_sessions += 1;
    }

    let spared_stable_id = {
        let map = handles.read().await;
        map.get(SPARED).context("spared handle")?.current_status().await.stable_id
    };
    assert!(
        spared_stable_id.is_some(),
        "the spared enrollment must have a live QUIC connection id to compare against; {}",
        log.context()
    );
    let spared_hellos_before = server.observations(SPARED).await.hellos;
    let spared_heartbeats_before = server.observations(SPARED).await.heartbeats;
    assert_eq!(
        spared_hellos_before,
        1,
        "the spared enrollment handshook exactly once so far; {}",
        log.context()
    );

    // --- The revocation ----------------------------------------------------
    //
    // The access point starts refusing one identity (what `revoke_executor` and
    // the §6.7.1 reaper do to `issued_svids`) and drops only that connection.
    server.revoke_svid_for(REVOKED).await;
    server.close_connections_for(REVOKED).await;

    let went_terminal = wait_until(Duration::from_secs(20), || {
        let handles = handles.clone();
        async move {
            let map = handles.read().await;
            match map.get(REVOKED) {
                Some(h) => h.current_status().await.svid_revoked,
                None => false,
            }
        }
    })
    .await;
    let revoked_status = {
        let map = handles.read().await;
        map.get(REVOKED).context("revoked handle")?.current_status().await
    };
    log.record(format!("revoked status = {revoked_status:?}"));
    assert!(
        went_terminal,
        "the revoked enrollment must go terminal rather than reconnect forever against \
         an identity the server has already refused; status={revoked_status:?}; {}",
        log.context()
    );
    assert_eq!(
        revoked_status.state,
        RuntimeState::Lost,
        "a terminal enrollment reports Lost, which is what `ah enroll status` renders; {}",
        log.context()
    );

    // Its task really stopped: give it a window several backoff schedules long
    // and require that it never handshakes again. A task that kept looping
    // would keep producing refusals at the mock.
    let refusals_at_terminal = server.observations(REVOKED).await.refusals;
    assert!(
        refusals_at_terminal >= 1,
        "the mock must actually have refused the revoked identity — otherwise the \
         status flag above could have come from anywhere; {}",
        log.context()
    );
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        server.observations(REVOKED).await.refusals,
        refusals_at_terminal,
        "a terminal enrollment must stop its reconnect loop; it kept dialing; {}",
        log.context()
    );

    // --- …and the sibling is untouched -------------------------------------
    //
    // The daemon process survives (the pool still holds both tasks' handles and
    // is still serving), the sibling's QUIC connection is the SAME one — same
    // `stable_id`, no second `Hello` — and it is still heartbeating over it.
    let spared_status = {
        let map = handles.read().await;
        map.get(SPARED).context("spared handle")?.current_status().await
    };
    log.record(format!("spared status = {spared_status:?}"));
    assert_eq!(
        spared_status.state,
        RuntimeState::Available,
        "the sibling must still be Available; {}",
        log.context()
    );
    assert!(
        !spared_status.svid_revoked,
        "one enrollment's revocation must not be recorded against another; {}",
        log.context()
    );
    assert_eq!(
        spared_status.stable_id,
        spared_stable_id,
        "the sibling must keep the SAME QUIC connection — a reconnect would have \
         aborted its running session, which is exactly what §6.7.1 forbids; {}",
        log.context()
    );
    let spared_obs = server.observations(SPARED).await;
    assert_eq!(
        spared_obs.hellos,
        spared_hellos_before,
        "the sibling must not have re-handshaked; {}",
        log.context()
    );
    assert_eq!(
        spared_obs.refusals,
        0,
        "the sibling's identity was never refused; {}",
        log.context()
    );
    let still_beating = wait_until(Duration::from_secs(10), || {
        let server = &server;
        async move { server.observations(SPARED).await.heartbeats > spared_heartbeats_before + 2 }
    })
    .await;
    assert!(
        still_beating,
        "the sibling must still be heartbeating on its original connection \
         (before={spared_heartbeats_before}, now={}); {}",
        server.observations(SPARED).await.heartbeats,
        log.context()
    );

    // Its running session survived with it: the activity row still exists (a
    // tear-down would have removed it) and still reports the open session.
    {
        let activity = pool.activity();
        let map = activity.read().await;
        let row = map.get(SPARED).with_context(|| {
            format!(
                "the sibling's activity row must survive — its absence means the pool tore \
                 the enrollment down; {}",
                log.context()
            )
        })?;
        assert_eq!(
            row.lock().await.open_sessions,
            1,
            "the sibling's running session must survive the other enrollment's \
             revocation; {}",
            log.context()
        );
    }

    // The daemon process keeps running to service every other enrollment: the
    // pool still lists both rows, so nothing tore the multiplexer down.
    let listed: Vec<String> = pool.list().await.into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        listed,
        vec![SPARED.to_string(), REVOKED.to_string()],
        "the pool must still hold both enrollments; {}",
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_remint_is_rate_limited_after_repeated_revocation
// =============================================================================

/// A [`RevocationRecovery`] that records when it was asked and hands back a
/// freshly issued SVID, so the executor genuinely re-dials with new material
/// every round.
///
/// It never fails, which is the hostile case for a rate limit: every re-mint
/// succeeds, every reconnect is refused again, and the only thing standing
/// between the device and an unbounded stream of mint requests is the limiter.
struct RecordingRemint {
    ca_cert_der: Vec<u8>,
    ca: Arc<mock_fleet_access_point::TestCa>,
    connector: Arc<TestConnector>,
    target: std::net::SocketAddr,
    calls: Arc<Mutex<Vec<Instant>>>,
}

impl RecordingRemint {
    async fn call_instants(&self) -> Vec<Instant> {
        self.calls.lock().await.clone()
    }
}

#[async_trait::async_trait]
impl RevocationRecovery for RecordingRemint {
    async fn remint(&self, entry: &EnrollmentEntry) -> Result<EnrollmentEntry> {
        self.calls.lock().await.push(Instant::now());
        let _ = &self.ca_cert_der;
        let (cert_der, key_der) = issue_leaf(
            &self.ca,
            &format!("spiffe://example.org/ah/executor/{}", entry.name),
            &[],
            true,
        )?;
        self.connector
            .insert(
                &entry.name,
                TestSvidBlob {
                    cert_der,
                    key_der,
                    target: self.target,
                },
            )
            .await;
        Ok(entry.clone())
    }
}

/// Fleet Connect M3 verification entry.
///
/// A device whose SVID is revoked on every connect backs off exponentially
/// instead of minting on every retry.
///
/// The failure this guards against is not hypothetical: the recovery path
/// reconnects *immediately* after a successful re-mint (a laptop waking up
/// should rejoin at once), so a device the server refuses every time would
/// otherwise mint as fast as a loopback QUIC handshake completes — thousands of
/// mints a minute against an endpoint §2.4.5 rate-limits per user.
///
/// The schedule is supplied rather than inferred, and the assertion is made
/// against the **jitter floor** (`0.5 ×` the scheduled step, per
/// `BackoffPolicy::delay_for_attempt_jittered`) so a jittered run cannot fail a
/// correct implementation, while an implementation with no limit at all — whose
/// gaps are single-digit milliseconds — fails on the second mint.
#[tokio::test(flavor = "multi_thread")]
async fn test_remint_is_rate_limited_after_repeated_revocation() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_remint_is_rate_limited_after_repeated_revocation");

    const NAME: &str = "always-revoked";
    // Four steps is enough to show growth without making the test slow: the
    // worst-case jittered total is 1.5 × (100+200+400+800) ms ≈ 2.25 s.
    let schedule = vec![
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(400),
        Duration::from_millis(800),
    ];

    let ca = Arc::new(generate_test_ca());
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    let (cert_der, key_der) = issue_leaf(
        &ca,
        "spiffe://example.org/ah/executor/always-revoked",
        &[],
        true,
    )?;
    connector
        .insert(
            NAME,
            TestSvidBlob {
                cert_der,
                key_der,
                target: server.addr(),
            },
        )
        .await;

    // The server refuses this identity from the very first Hello and never
    // relents — a device whose SVID is revoked on every connect.
    server.revoke_svid_for(NAME).await;

    let recovery = Arc::new(RecordingRemint {
        ca_cert_der: ca.cert.der().to_vec(),
        ca: ca.clone(),
        connector: connector.clone(),
        target: server.addr(),
        calls: Arc::new(Mutex::new(Vec::new())),
    });

    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: schedule.clone(),
            cap: *schedule.last().expect("non-empty schedule"),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    // Wait for five re-mints: the first (undelayed, so a woken laptop rejoins
    // at once) plus one per scheduled step.
    let want = schedule.len() + 1;
    let started = Instant::now();
    let saw_enough = wait_until(Duration::from_secs(30), || {
        let recovery = recovery.clone();
        async move { recovery.call_instants().await.len() >= want }
    })
    .await;
    let calls = recovery.call_instants().await;
    log.record(format!(
        "observed {} re-mints in {:?}; refusals={}",
        calls.len(),
        started.elapsed(),
        server.observations(NAME).await.refusals
    ));
    assert!(
        saw_enough,
        "the recovery must keep trying — a rate limit that stops re-minting entirely \
         would strand the device; observed {} of {want}; {}",
        calls.len(),
        log.context()
    );

    let gaps: Vec<Duration> = calls.windows(2).map(|pair| pair[1] - pair[0]).collect();
    log.record(format!("inter-mint gaps = {gaps:?}"));

    for (index, step) in schedule.iter().enumerate() {
        // `delay_for_attempt_jittered` multiplies the scheduled step by a
        // uniform factor in [0.5, 1.5), so 0.5 × is the floor a correct
        // implementation can produce.
        let floor = *step / 2;
        assert!(
            gaps[index] >= floor,
            "re-mint #{} must be held back by at least the jitter floor of its scheduled \
             step ({floor:?}), but came {:?} after the previous one — that is the \
             unthrottled mint loop §2.4.5's budget exists to prevent; gaps={gaps:?}; {}",
            index + 2,
            gaps[index],
            log.context()
        );
    }
    assert!(
        gaps[schedule.len() - 1] > gaps[0],
        "the limit must BACK OFF, not merely throttle to a constant: the last observed \
         gap ({:?}) must exceed the first ({:?}); gaps={gaps:?}; {}",
        gaps[schedule.len() - 1],
        gaps[0],
        log.context()
    );

    // The device really is stuck in the refusal loop — every dial was refused,
    // and it dialed once per mint rather than spinning between them.
    let observations = server.observations(NAME).await;
    assert_eq!(
        observations.hellos,
        observations.refusals,
        "every handshake in this test must have been refused; {}",
        log.context()
    );
    assert!(
        connector.connects_for(NAME).await <= (calls.len() as u64) + 2,
        "the executor must not be re-dialing between rate-limited mints; dials={} \
         mints={}; {}",
        connector.connects_for(NAME).await,
        calls.len(),
        log.context()
    );

    // Each re-mint really produced a NEW identity, so the loop is "mint, dial,
    // be refused" and not "dial the same refused certificate again".
    let mut serials = observations.serials.clone();
    let before_dedup = serials.len();
    serials.sort();
    serials.dedup();
    assert_eq!(
        serials.len(),
        before_dedup,
        "every re-minted SVID must be distinct, or the fixture is not exercising a \
         re-mint at all; {}",
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

/// Fleet Connect M3 regression test.
///
/// A failed handshake between two identity refusals must not restart the
/// re-mint rate limit at zero.
///
/// The limit's counter is cleared when the access point **accepts** the
/// identity, because that ends the recovery episode. It was originally cleared
/// whenever `drive_connection` returned at all — which includes the
/// `Hello`/`HelloAck` exchange failing *before* any identity was accepted: a
/// stream error, or a rejection about this attempt rather than about the
/// certificate ("the gateway claim is held by another node" is a real, recurring
/// answer in a multi-node deployment). A device meeting one of those between two
/// refusals therefore minted with zero delay on every round trip, which is
/// exactly the unthrottled mint loop §2.4.5's budget exists to prevent.
///
/// The mock alternates the two answers, so every re-mint here is preceded by one
/// per-attempt rejection. A correct implementation still walks the schedule; one
/// that resets on a failed handshake produces a flat sequence of near-zero gaps.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_failed_handshake_does_not_reset_the_mint_rate_limit() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_a_failed_handshake_does_not_reset_the_mint_rate_limit");

    const NAME: &str = "flapping-and-revoked";
    let schedule = vec![
        Duration::from_millis(50),
        Duration::from_millis(150),
        Duration::from_millis(400),
    ];

    let ca = Arc::new(generate_test_ca());
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    let (cert_der, key_der) = issue_leaf(
        &ca,
        &format!("spiffe://example.org/ah/executor/{NAME}"),
        &[],
        true,
    )?;
    connector
        .insert(
            NAME,
            TestSvidBlob {
                cert_der,
                key_der,
                target: server.addr(),
            },
        )
        .await;

    // The identity is refused forever, AND every second handshake fails for an
    // unrelated reason. Both are permanent, so the only thing that can vary
    // between runs is the jitter.
    server.revoke_svid_for(NAME).await;
    server.reject_every_other_hello_for(NAME).await;

    let recovery = Arc::new(RecordingRemint {
        ca_cert_der: ca.cert.der().to_vec(),
        ca: ca.clone(),
        connector: connector.clone(),
        target: server.addr(),
        calls: Arc::new(Mutex::new(Vec::new())),
    });

    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: schedule.clone(),
            cap: *schedule.last().expect("non-empty schedule"),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    let want = schedule.len() + 1;
    let saw_enough = wait_until(Duration::from_secs(30), || {
        let recovery = recovery.clone();
        async move { recovery.call_instants().await.len() >= want }
    })
    .await;
    let calls = recovery.call_instants().await;
    let observations = server.observations(NAME).await;
    log.record(format!(
        "observed {} re-mints; hellos={} refusals={}",
        calls.len(),
        observations.hellos,
        observations.refusals
    ));
    assert!(
        saw_enough,
        "the recovery must keep trying; observed {} of {want}; {}",
        calls.len(),
        log.context()
    );

    // The premise: the two answers really did interleave. Without this, a mock
    // that never issued the per-attempt rejection would make the assertion
    // below a restatement of the plain rate-limit test.
    assert!(
        observations.hellos > observations.refusals,
        "the mock must have rejected some handshakes for a reason OTHER than the \
         identity, or this test is not exercising the interleaving at all; \
         hellos={} refusals={}; {}",
        observations.hellos,
        observations.refusals,
        log.context()
    );

    let gaps: Vec<Duration> = calls.windows(2).map(|pair| pair[1] - pair[0]).collect();
    log.record(format!("inter-mint gaps = {gaps:?}"));
    for (index, step) in schedule.iter().enumerate() {
        let floor = *step / 2;
        assert!(
            gaps[index] >= floor,
            "re-mint #{} must still be held back by the jitter floor of its scheduled \
             step ({floor:?}) even though a handshake failed in between, but came {:?} \
             after the previous one; gaps={gaps:?}; {}",
            index + 2,
            gaps[index],
            log.context()
        );
    }

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_enroll_install_promotes_auto_row_in_place
// =============================================================================

/// A throwaway host: its own enrollment state directory and its own login
/// session store, so nothing here can read or write the developer's state.
struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    paths: EnrollmentPaths,
    session_path: PathBuf,
}

impl Host {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let root = tmp.path().to_path_buf();
        let state_dir = root.join("state").join("agent-harbor").join("enrollment-daemon");
        std::fs::create_dir_all(&state_dir).expect("create state dir");
        let session_path = root.join("credentials").join("vault").join("session.json");
        Self {
            paths: EnrollmentPaths {
                state_dir,
                control_socket: root.join("enroll.sock"),
            },
            session_path,
            root,
            _tmp: tmp,
        }
    }

    fn context(&self) -> FleetContext {
        FleetContext {
            paths: self.paths.clone(),
            session_path: self.session_path.clone(),
            accept_remote_tasks: true,
        }
    }

    fn load_registry(&self) -> EnrollmentRegistry {
        EnrollmentRegistry::load_or_default(&self.paths.registry_path()).expect("load registry")
    }

    /// Stage exactly what a redeemed auto enrollment has on disk: the staged
    /// bootstrap payload naming the server-authoritative executor id, and a
    /// **real**, currently-valid SVID in the directory the production connector
    /// writes it to.
    ///
    /// Real rather than a placeholder because M3 made the daemon's
    /// "is a still-valid SVID present?" test parse the certificate: a fake one
    /// would be read as unusable and the assertions about the SVID surviving
    /// would be about a file nobody would have reconnected with anyway.
    fn stage_redeemed_auto_row(
        &self,
        registry: &mut EnrollmentRegistry,
        ca: &mock_fleet_access_point::TestCa,
        name: &str,
        server: &str,
    ) -> Result<()> {
        let dir = self.paths.per_enrollment_dir(name);
        let identity = dir.join(name);
        std::fs::create_dir_all(&identity).context("create identity dir")?;
        let (cert_der, key_der) = issue_leaf(
            ca,
            &format!("spiffe://example.org/ah/executor/{name}"),
            &[],
            true,
        )?;
        std::fs::write(
            identity.join("cert.pem"),
            pem_block("CERTIFICATE", &cert_der),
        )
        .context("write cert.pem")?;
        std::fs::write(identity.join("key.pem"), pem_block("PRIVATE KEY", &key_der))
            .context("write key.pem")?;
        std::fs::write(
            identity.join("ca.pem"),
            pem_block("CERTIFICATE", ca.cert.der()),
        )
        .context("write ca.pem")?;
        std::fs::write(
            dir.join("bootstrap.json"),
            serde_json::json!({
                "vm_id": format!("exec-{name}"),
                "tenant_id": "org-test",
                // Token scrubbed, exactly as the connector leaves it after a
                // successful redemption.
                "enrollment": {},
            })
            .to_string(),
        )
        .context("write bootstrap.json")?;

        let mut row = EnrollmentEntry::new(name, server).with_source(EnrollmentSource::Auto);
        row.identity_provider = IdentityProviderKind::Spiffe;
        row.bootstrap_source = Some(dir.join("bootstrap.json"));
        row.fleet_url = Some(format!("https://fleet.example:4433/{name}"));
        registry.upsert(row);
        Ok(())
    }

    fn write_session(&self, server: &str) {
        std::fs::create_dir_all(self.session_path.parent().expect("vault dir"))
            .expect("create vault dir");
        let mut map = serde_json::Map::new();
        map.insert(
            server.to_string(),
            serde_json::json!({
                "server": server,
                "access_token": "access-token",
                "refresh_token": "refresh-token",
                "device_name": "fleet-connect-m3-host",
            }),
        );
        std::fs::write(
            &self.session_path,
            serde_json::to_vec(&serde_json::json!({ "sessions": map })).expect("encode sessions"),
        )
        .expect("write session store");
    }
}

fn pem_block(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let wrapped = body
        .as_bytes()
        .chunks(64)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        wrapped.join("\n")
    )
}

/// Fleet Connect M3 verification entry.
///
/// `ah enroll install` over an auto row flips `source` to `operator`, preserves
/// the SVID and `executor_id`, and makes the row immune to subsequent
/// reconciliation.
///
/// Executor-Enrollment.md §2.4.4 calls this "the escape hatch for a user who
/// wants their machine to stay enrolled on terms they control rather than the
/// daemon's" — so an install that kept the name and lost the identity would
/// charge the user the re-enrollment ceremony the hatch exists to avoid.
///
/// The immunity half is asserted against a **control row**: a second auto row on
/// the same host, staged identically, is left un-promoted. The pass that must
/// leave the promoted row alone is the same pass that removes the control, in
/// the same call — so "immune" cannot be satisfied by a reconciliation that
/// simply did nothing.
#[tokio::test]
async fn test_enroll_install_promotes_auto_row_in_place() -> Result<()> {
    let log = TestLog::create("test_enroll_install_promotes_auto_row_in_place");
    let host = Host::new();
    let ca = generate_test_ca();

    const PROMOTED: &str = "laptop.example";
    const CONTROL: &str = "control.example";
    let promoted_server = format!("https://{PROMOTED}");
    let control_server = format!("https://{CONTROL}");

    let mut registry = EnrollmentRegistry::default();
    host.stage_redeemed_auto_row(&mut registry, &ca, PROMOTED, &promoted_server)?;
    host.stage_redeemed_auto_row(&mut registry, &ca, CONTROL, &control_server)?;
    registry.save_atomic(&host.paths.registry_path()).context("save registry")?;

    let identity_dir = host.paths.per_enrollment_dir(PROMOTED).join(PROMOTED);
    let cert_before = std::fs::read(identity_dir.join("cert.pem")).context("read cert.pem")?;
    let bootstrap_before =
        std::fs::read(host.paths.per_enrollment_dir(PROMOTED).join("bootstrap.json"))
            .context("read bootstrap.json")?;
    let before = host.load_registry();
    let promoted_before = before.get(PROMOTED).context("the auto row exists before")?.clone();
    assert_eq!(
        promoted_before.source,
        EnrollmentSource::Auto,
        "the premise of this test is a daemon-owned row; {}",
        log.context()
    );

    // --- The escape hatch: the real binary, no new identity material ---------
    let output = std::process::Command::new(ah_bin())
        .arg("enroll")
        .arg("--state-dir")
        .arg(&host.paths.state_dir)
        .arg("--control-socket")
        .arg(&host.paths.control_socket)
        .arg("install")
        .arg("--remote-server")
        .arg(&promoted_server)
        .arg("--name")
        .arg(PROMOTED)
        .env("HOME", &host.root)
        .env("AH_HOME", &host.root)
        .output()
        .context("run ah enroll install")?;
    log.record(format!(
        "install status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "ah enroll install must succeed; {}",
        log.context()
    );

    let after = host.load_registry();
    let promoted = after.get(PROMOTED).context("the promoted row must still exist")?;
    assert_eq!(
        promoted.source,
        EnrollmentSource::Operator,
        "§2.4.4: the row is promoted to operator; {}",
        log.context()
    );
    assert_eq!(
        promoted.bootstrap_source,
        promoted_before.bootstrap_source,
        "the promoted row must keep pointing at its staged bootstrap payload — that \
         pointer is how the connector finds the identity directory, so losing it loses \
         the SVID; {}",
        log.context()
    );
    assert_eq!(
        promoted.fleet_url,
        promoted_before.fleet_url,
        "the promoted row must keep the fleet QUIC target the mint handed it; an \
         install with no --fleet-url is not a statement that there is none; {}",
        log.context()
    );
    assert_eq!(
        promoted.identity_provider,
        IdentityProviderKind::Spiffe,
        "the promoted row must keep redeeming through the SPIFFE/bootstrap path; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read(identity_dir.join("cert.pem")).context("read cert.pem after")?,
        cert_before,
        "'keeping the existing SVID' is byte-for-byte: the certificate on disk must be \
         untouched; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read(host.paths.per_enrollment_dir(PROMOTED).join("bootstrap.json"))
            .context("read bootstrap.json after")?,
        bootstrap_before,
        "the staged payload carries the server-authoritative executor id; rewriting it \
         would re-point the row at a different executor; {}",
        log.context()
    );
    assert!(
        after.get(CONTROL).is_some_and(|row| row.source == EnrollmentSource::Auto),
        "installing over one row must not touch another; {}",
        log.context()
    );

    // --- Immune to subsequent reconciliation --------------------------------
    //
    // The session store names the CONTROL row's server only. A pass therefore
    // wants the promoted row gone — it is `auto`-shaped, has no session, and is
    // exactly what `reconcile_once` removes — except that it is no longer
    // daemon-owned. The control row proves the pass was awake.
    host.write_session(&control_server);
    let (summary, _) = reconcile_once(&host.context()).await.context("reconcile")?;
    log.record(format!("reconcile summary = {}", summary.to_json()));
    assert!(
        summary.operator_rows_untouched.contains(&PROMOTED.to_string()),
        "the promoted row must be reported as an operator row the pass left alone; \
         summary={}; {}",
        summary.to_json(),
        log.context()
    );

    // Now take the control's session away too, so the pass tears down every auto
    // row it owns — the harshest input — and the promoted row must still stand.
    std::fs::remove_file(&host.session_path).context("remove session store")?;
    let (summary, _) =
        reconcile_once(&host.context()).await.context("reconcile with no sessions")?;
    log.record(format!("second reconcile summary = {}", summary.to_json()));
    assert!(
        summary.removed.contains(&CONTROL.to_string()),
        "the control row must be removed, or 'immune' is a claim about a pass that did \
         nothing; summary={}; {}",
        summary.to_json(),
        log.context()
    );
    assert!(
        !host.paths.per_enrollment_dir(CONTROL).exists(),
        "the control row's identity material must be wiped; {}",
        log.context()
    );

    let final_registry = host.load_registry();
    let promoted = final_registry
        .get(PROMOTED)
        .with_context(|| {
            format!(
                "the promoted row must survive a pass that deleted every auto row; \
                 rows={:?}; {}",
                final_registry.enrollments.iter().map(|r| &r.name).collect::<Vec<_>>(),
                log.context()
            )
        })?
        .clone();
    assert_eq!(
        promoted.source,
        EnrollmentSource::Operator,
        "and it must still be the operator row the user asked for; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read(identity_dir.join("cert.pem")).context("read cert.pem at the end")?,
        cert_before,
        "reconciliation must not wipe a promoted row's identity material; {}",
        log.context()
    );
    Ok(())
}
