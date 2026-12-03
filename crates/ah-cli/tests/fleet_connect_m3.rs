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
//! * `test_pausing_an_enrollment_stops_its_remint_episode`
//! * `test_policy_denied_mint_fails_closed_naming_the_policy`
//! * `test_enroll_status_reports_remint_activity`
//! * `test_remint_episode_does_not_disturb_a_sibling_enrollment`
//!
//! plus three regression tests that belong with them,
//! `test_a_failed_handshake_does_not_reset_the_mint_rate_limit`,
//! `test_a_hub_closing_the_handshake_reports_its_close_code_and_reason` and
//! `test_a_hub_refusal_is_named_and_a_persistent_one_backs_off`.
//!
//! The last four are the **recovering** pool — one with a
//! [`RevocationRecovery`] installed — which is the configuration the per-user
//! daemon runs and the one where a refused identity produces activity rather
//! than silence: it can be paused mid-episode, it can be refused by policy
//! rather than by circumstance, it has activity worth reporting, and it does all
//! of that beside a sibling enrollment that must not notice.
//!
//! [`RevocationRecovery`]: ah_cli::server::enrollment_pool::RevocationRecovery
//!
//! The first and third drive a real [`EnrollmentPool`] over real mTLS QUIC
//! against the shared mock access point, because the behaviour under test is
//! the *supervisor's*: what one enrollment's task does to its siblings, and how
//! often it is willing to ask the mint for a new identity. The second drives the
//! real `ah login --bootstrap-token-file` binary and the real reconciliation pass, because
//! promotion is a registry decision and §2.4.4's "immune to subsequent
//! reconciliation" is a claim about the pass, not about the CLI.
//!
//! The end-to-end entry (real server, real daemon, real mint, real revocation)
//! is `fleet_connect_m3_e2e.rs`.
//!
//! [`EnrollmentPool`]: ah_cli::server::enrollment_pool::EnrollmentPool

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::enroll::paths::EnrollmentPaths;
use ah_cli::fleet::{FleetContext, reconcile_once};
use ah_cli::server::enrollment_pool::{
    BackoffPolicy, EnrollmentPool, RemintRefusal, RevocationRecovery, RuntimeState,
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
        "a terminal enrollment reports Lost, which is what `ah login status` renders; {}",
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
    async fn remint(
        &self,
        entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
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
// test_a_hub_closing_the_handshake_reports_its_close_code_and_reason
// =============================================================================

/// Regression: when the access point closes the QUIC connection in the middle
/// of the `Hello`/`HelloAck` exchange, the daemon must report the close it
/// received — the QUIC variant, the application error code and the peer's
/// reason — rather than only "the handshake failed".
///
/// It previously did neither: the log printed the outermost `anyhow` context
/// alone ("open bidi control stream"), a stream read error was flattened to
/// "connection lost", and the status surface recorded nothing for a failed
/// handshake. An operator looking at a daemon that failed thousands of
/// handshakes a day could not tell a hub that refused it from one that was
/// overloaded or restarting.
///
/// The mock reads the executor's `Hello` and then closes the connection with a
/// known code and a reason that is not clean text, so the test also pins that
/// the remote reason reaches `ah login status` escaped.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_hub_closing_the_handshake_reports_its_close_code_and_reason() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_a_hub_closing_the_handshake_reports_its_close_code_and_reason");

    const NAME: &str = "closed-mid-handshake";
    const CLOSE_CODE: u32 = 0x4842_0007;
    const CLOSE_REASON: &[u8] = b"hub overloaded\n\x1b[2J";
    // `sanitize_reason`'s spelling of CLOSE_REASON: control characters escaped.
    const EXPECTED: &str =
        "quic application_closed code=0x48420007 reason=\"hub overloaded\\n\\u{1b}[2J\"";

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
    server.close_on_hello_for(NAME, CLOSE_CODE, CLOSE_REASON).await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    // Each reconnect clears `last_error` the moment QUIC comes up (`Available`)
    // and the failed handshake records it again, so the whole expectation is
    // checked on one snapshot inside the wait: a status read afterwards could
    // land in that window and see `None`.
    let handles = pool.handles();
    let reported = wait_until(Duration::from_secs(30), || {
        let handles = handles.clone();
        async move {
            let map = handles.read().await;
            match map.get(NAME) {
                Some(h) => h.current_status().await.last_error.is_some_and(|err| {
                    err.starts_with("Hello/HelloAck handshake failed: ") && err.contains(EXPECTED)
                }),
                None => false,
            }
        }
    })
    .await;
    let status = {
        let map = handles.read().await;
        map.get(NAME).context("closed-mid-handshake handle")?.current_status().await
    };
    let observations = server.observations(NAME).await;
    log.record(format!(
        "status = {status:?}; hellos={} heartbeats={}",
        observations.hellos, observations.heartbeats
    ));

    // The premise: the close happened during the handshake, after the hub read
    // a `Hello`, and no connection ever got past it.
    assert!(
        observations.hellos >= 1 && observations.heartbeats == 0,
        "the mock must have closed connections mid-handshake; hellos={} heartbeats={}; {}",
        observations.hellos,
        observations.heartbeats,
        log.context()
    );
    assert!(
        reported,
        "the daemon's status must say the handshake failed and carry the hub's close \
         as {EXPECTED:?}, but `ah login status` would have shown {:?}; {}",
        status.last_error,
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_a_hub_refusal_is_named_and_a_persistent_one_backs_off
// =============================================================================

/// Regression: a hub that refuses a `Hello` closes the connection with a code
/// naming the refusal (Executor-Enrollment §4.2.1), and the daemon must
/// (a) name that refusal on the status surface next to the `HelloAck` message,
/// and (b) back off along the §6.7.1 schedule when the refusal is one no retry
/// can lift (a tenant mismatch), while it keeps retrying at the first step for
/// one that is about the attempt (another gateway holds the lease).
///
/// Before, the hub dropped the connection (code 0, no reason) and the daemon
/// retried every failed handshake at the schedule's first step: a misconfigured
/// machine hit its hub about once a second, all day, and its status could not
/// say which refusal it was meeting.
///
/// Two enrollments run side by side in one pool against the mock access point,
/// which refuses each the way the real access point does: a refusing
/// `HelloAck`, then the close.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_hub_refusal_is_named_and_a_persistent_one_backs_off() -> Result<()> {
    use ah_connectivity::control_messages::HelloRefusal;

    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_a_hub_refusal_is_named_and_a_persistent_one_backs_off");

    const MISMATCHED: &str = "refused-tenant-mismatch";
    const CONTENDED: &str = "refused-gateway-claim-held";
    const MISMATCH_MESSAGE: &str = "tenant validation failed: tenant mismatch";
    const CLAIM_MESSAGE: &str = "executor connection is owned by another gateway";
    // What `ah login status` shows for each: the HelloAck message, then the
    // close it came with, named.
    const MISMATCH_EXPECTED: &str = "Hello/HelloAck handshake failed: HelloAck rejected \
        enrollment: tenant validation failed: tenant mismatch: quic application_closed \
        code=0x4852544e (hello_refused_tenant_mismatch) reason=\"hello refused: tenant mismatch\"";
    const CLAIM_EXPECTED: &str = "Hello/HelloAck handshake failed: HelloAck rejected \
        enrollment: executor connection is owned by another gateway: quic application_closed \
        code=0x48524748 (hello_refused_gateway_claim_held) \
        reason=\"hello refused: executor is owned by another gateway\"";

    let ca = Arc::new(generate_test_ca());
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    for name in [MISMATCHED, CONTENDED] {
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
    server
        .refuse_hello_for(MISMATCHED, HelloRefusal::TenantMismatch, MISMATCH_MESSAGE)
        .await;
    server
        .refuse_hello_for(CONTENDED, HelloRefusal::GatewayClaimHeld, CLAIM_MESSAGE)
        .await;

    let pool = EnrollmentPool::new(pool_config(connector.clone()));
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![
        entry(MISMATCHED, &remote),
        entry(CONTENDED, &remote),
    ]))
    .await;

    // `tight_for_tests`: 10, 20, 50, 100, 150, 200 ms (capped). Four refusals
    // of each are enough to tell a walked schedule from a flat one. Each
    // reconnect clears `last_error` the moment QUIC comes up, so the error is
    // captured on a snapshot that has it.
    let tight = BackoffPolicy::tight_for_tests();
    let handles = pool.handles();
    let seen: Arc<Mutex<std::collections::HashMap<&'static str, String>>> = Arc::default();
    let settled = wait_until(Duration::from_secs(60), || {
        let (handles, seen) = (handles.clone(), seen.clone());
        async move {
            let map = handles.read().await;
            let mut done = true;
            for name in [MISMATCHED, CONTENDED] {
                let Some(handle) = map.get(name) else {
                    return false;
                };
                let status = handle.current_status().await;
                if let Some(err) = status.last_error {
                    seen.lock().await.insert(name, err);
                }
                done &= status.backoff_trace.len() >= 4;
            }
            done && seen.lock().await.len() == 2
        }
    })
    .await;
    let (mismatched, contended) = {
        let map = handles.read().await;
        (
            map.get(MISMATCHED).context("mismatched handle")?.current_status().await,
            map.get(CONTENDED).context("contended handle")?.current_status().await,
        )
    };
    let seen = seen.lock().await.clone();
    log.record(format!(
        "settled={settled}\nmismatched={mismatched:?}\ncontended={contended:?}\nseen={seen:?}"
    ));
    assert!(
        settled,
        "both enrollments must be refused repeatedly; {}",
        log.context()
    );

    assert_eq!(
        seen.get(MISMATCHED).map(String::as_str),
        Some(MISMATCH_EXPECTED),
        "the status must name the tenant-mismatch refusal; {}",
        log.context()
    );
    assert_eq!(
        seen.get(CONTENDED).map(String::as_str),
        Some(CLAIM_EXPECTED),
        "the status must name the gateway-claim refusal; {}",
        log.context()
    );
    assert_eq!(
        &mismatched.backoff_trace[..4],
        &tight.schedule[..4],
        "a persistent refusal must walk the reconnect schedule; {}",
        log.context()
    );
    assert!(
        contended.backoff_trace.iter().all(|delay| *delay == tight.schedule[0]),
        "a refusal about the attempt retries at the first step; trace={:?}; {}",
        contended.backoff_trace,
        log.context()
    );
    assert!(!mismatched.svid_revoked && !contended.svid_revoked);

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
            declared: Default::default(),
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
/// `ah login --bootstrap-token-file` over an auto row flips `source` to `operator`, preserves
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
        .arg("login")
        .arg("--state-dir")
        .arg(&host.paths.state_dir)
        .arg("--control-socket")
        .arg(&host.paths.control_socket)
        .arg("--server")
        .arg(&promoted_server)
        .arg("--enrollment")
        .arg(PROMOTED)
        // No token: the promotion keeps the automatic row's SVID, and
        // `--identity-provider spiffe` (the default) selects the unattended form.
        .arg("--identity-provider")
        .arg("spiffe")
        .env("HOME", &host.root)
        .env("AH_HOME", &host.root)
        .reliable_output()
        .context("run ah login --bootstrap-token-file")?;
    log.record(format!(
        "install status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "ah login --bootstrap-token-file must succeed; {}",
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

// =============================================================================
// test_pausing_an_enrollment_stops_its_remint_episode
// =============================================================================

/// A [`RevocationRecovery`] that counts its calls and always succeeds, issuing a
/// genuinely new SVID each time so the executor re-dials with fresh material —
/// and that reports every ask and can refuse to let one finish.
///
/// Two things the plain counter could not do, both needed by
/// `test_pausing_an_enrollment_stops_its_remint_episode`:
///
/// * **Every ask is an event.** `announced` carries the ordinal of each call the
///   moment it is made, so "the episode asked the mint again" is something the
///   test waits on rather than something it infers from a counter read after a
///   sleep. That is what let a fixed settle window go away.
/// * **An ask need not be allowed to finish.** A call parks on `permits` until
///   the test grants one. With the gate empty, an episode that ignored a pause
///   announces exactly one unauthorized mint and stops there instead of
///   completing it, reconnecting and starting the cycle again — so a regression
///   reads as one crisp event rather than as however many mints a starved
///   runner happened to allow (the failure that made the old version flaky
///   reported 4 mints, then 10).
struct CountingRemint {
    ca: Arc<mock_fleet_access_point::TestCa>,
    connector: Arc<TestConnector>,
    target: std::net::SocketAddr,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    /// One permit per mint the test is willing to let finish.
    permits: Arc<tokio::sync::Semaphore>,
    /// The ordinal of each mint, sent as the call parks for permission.
    announced: tokio::sync::mpsc::UnboundedSender<usize>,
}

impl CountingRemint {
    fn new(
        ca: Arc<mock_fleet_access_point::TestCa>,
        connector: Arc<TestConnector>,
        target: std::net::SocketAddr,
        announced: tokio::sync::mpsc::UnboundedSender<usize>,
        initial_permits: usize,
    ) -> Self {
        Self {
            ca,
            connector,
            target,
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            permits: Arc::new(tokio::sync::Semaphore::new(initial_permits)),
            announced,
        }
    }

    /// The same recovery with the gate wide open, for the entries that only
    /// care how many times the mint ran.
    fn ungated(
        ca: Arc<mock_fleet_access_point::TestCa>,
        connector: Arc<TestConnector>,
        target: std::net::SocketAddr,
    ) -> Self {
        // The receiver is dropped immediately; `send` on a closed channel is an
        // ignored `Err`, which is exactly "nobody is watching the gate".
        let (announced, _) = tokio::sync::mpsc::unbounded_channel();
        Self::new(
            ca,
            connector,
            target,
            announced,
            tokio::sync::Semaphore::MAX_PERMITS,
        )
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Let `count` more mints finish.
    fn allow(&self, count: usize) {
        self.permits.add_permits(count);
    }
}

#[async_trait::async_trait]
impl RevocationRecovery for CountingRemint {
    async fn remint(
        &self,
        entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
        // Counted and announced BEFORE the gate: an episode that asked for a
        // mint it was not allowed to finish still asked, and that is the thing
        // a paused enrollment must never do.
        let ordinal = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let _ = self.announced.send(ordinal);
        let permit = self.permits.acquire().await.map_err(|err| {
            RemintRefusal::Transient(anyhow::anyhow!("the test's mint gate closed: {err}"))
        })?;
        permit.forget();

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
/// Pausing an enrollment stops its re-mint episode instead of hurrying it up.
///
/// The defect this pins is specific and counter-intuitive. `set_state` publishes
/// `Paused` and then pokes `notify_reload` — and `notify_reload` is the very
/// `Notify` the re-mint backoff waits on, so a pause *shortens* the wait. An
/// episode that does not re-read the state therefore answers "stop" by minting
/// SOONER, and keeps minting for as long as the server keeps refusing: a paused
/// laptop hammering the §2.4.5 rate-limited mint endpoint of the fleet its owner
/// just told it to leave alone.
///
/// The fixture is built so that failure is visible. The mock refuses this
/// identity on every `Hello`, so the episode never ends on its own.
///
/// **The pause is placed by observation, not by a clock.** The previous version
/// paused at an arbitrary moment and then sampled the mint counter after a fixed
/// ~600 ms "settle" window; under parallel load that window caught the episode
/// mid-dial, where the supervisor's own `Connecting` / `Available` writes
/// republish the state and a pause can be lost, and the test read 4 → 10 mints.
/// Here the schedule's third step is deliberately long, and the pause is
/// published only once the enrollment's own runtime status says the episode is
/// sitting in that step — `Lost`, `svid_revoked`, three attempts made and three
/// succeeded, which is reachable in exactly one place: after the third mint's
/// fresh identity was refused in turn. That state is a *level* held for the
/// whole backoff, not an edge, so polling for it cannot miss it however starved
/// the runtime is, and it puts the pause exactly where the defect lives — in the
/// `notify_reload` wait that `set_state`'s own poke cuts short.
///
/// The mint hook is gated too, so the blast radius of a regression is one
/// announcement rather than a load-dependent pile of them: a fourth mint can
/// say it was asked for, and cannot finish and start another cycle. The closing
/// resume is what makes the quiet mean something — the same task reaches the
/// mint again as soon as it is allowed to, so the silence was a decision and not
/// a stalled task.
#[tokio::test(flavor = "multi_thread")]
async fn test_pausing_an_enrollment_stops_its_remint_episode() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_pausing_an_enrollment_stops_its_remint_episode");

    const NAME: &str = "paused-and-revoked";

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
    // Refused from the first Hello and never relented: without a pause this
    // episode runs for as long as the process does.
    server.revoke_svid_for(NAME).await;

    // Three mints run to completion on their own; a fourth is the regression, and
    // the gate holds it so it can announce itself exactly once instead of
    // running away.
    const FREE_MINTS: usize = 3;
    let (announced_tx, mut announced) = tokio::sync::mpsc::unbounded_channel::<usize>();
    let recovery = Arc::new(CountingRemint::new(
        ca.clone(),
        connector.clone(),
        server.addr(),
        announced_tx,
        FREE_MINTS,
    ));
    // `delay_for_attempt(n)` is the wait before mint `n + 1`, so the first three
    // mints are quick and the *fourth* waits out `BACKOFF_STEP`. That long step
    // is the window the pause has to land in: it is where §6.7.1's rate limit
    // actually sleeps, and it is the one the pause's own `notify_reload` poke
    // cuts short. Jitter spreads it over [0.5, 1.5) of the base, so even the
    // shortest draw leaves seconds of margin for the poll below.
    const BACKOFF_STEP: Duration = Duration::from_secs(10);
    let schedule = vec![
        Duration::from_millis(100),
        Duration::from_millis(200),
        BACKOFF_STEP,
    ];
    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: schedule.clone(),
            cap: *schedule.last().expect("non-empty schedule"),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    // The episode is genuinely running before the pause — otherwise "it stopped"
    // would be indistinguishable from "it never started". Each mint announces
    // itself, so this waits on the episode's own progress rather than on a
    // clock.
    //
    // `EPISODE_TIMEOUT` is generous on purpose. It bounds a *positive* event
    // that a correct implementation always produces, so a slow runner only makes
    // the test slower; it can never make it pass or fail for the wrong reason.
    const EPISODE_TIMEOUT: Duration = Duration::from_secs(60);
    let mut minted = 0usize;
    while minted < FREE_MINTS {
        minted = tokio::time::timeout(EPISODE_TIMEOUT, announced.recv())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "the recovery episode must reach its mint {FREE_MINTS} times before the \
                     pause, or this test proves nothing; it got to {}; {}",
                    recovery.calls(),
                    log.context()
                )
            })?
            .context("the mint gate's channel must stay open while the pool runs")?;
        log.record(format!("mint {minted} asked for"));
    }

    // --- Wait for the episode to be sitting in its rate limit ---------------
    //
    // This is where the pause has to land, and it is identified by the
    // enrollment's own published status rather than by elapsed time:
    //
    // * `Lost` + `svid_revoked` — a refusal has been recorded and the episode
    //   owns the task.
    // * `remints_succeeded == 3` — the third mint has *returned*, so this is not
    //   the window inside it.
    // * `remint_attempts == 3` — and the fourth has not been counted yet, so the
    //   task is before the mint and after the refusal.
    //
    // Those three together are reachable in exactly one place: the
    // `BACKOFF_STEP` wait before the fourth mint. It is a level held for the
    // whole step, so a poll cannot miss it, and pausing there is what exercises
    // the re-read *after* the wait — `set_state`'s poke wakes that wait early,
    // which is the counter-intuitive part of the defect.
    let handles = pool.handles();
    let in_the_rate_limit = wait_until(EPISODE_TIMEOUT, || {
        let handles = handles.clone();
        async move {
            let map = handles.read().await;
            let Some(handle) = map.get(NAME) else {
                return false;
            };
            let status = handle.current_status().await;
            status.state == RuntimeState::Lost
                && status.svid_revoked
                && status.remints_succeeded == FREE_MINTS as u64
                && status.remint_attempts == FREE_MINTS as u32
        }
    })
    .await;
    assert!(
        in_the_rate_limit,
        "the episode must reach the rate-limited wait before its fourth mint, or the \
         pause below lands somewhere this test did not choose; {}",
        log.context()
    );

    // --- The pause ----------------------------------------------------------
    pool.set_state(NAME, ah_enroll_config::EnrollmentState::Paused)
        .await
        .context("pause the enrollment")?;
    let at_pause = recovery.calls();
    let refusals_at_pause = server.observations(NAME).await.refusals;
    log.record(format!(
        "paused during the rate limit after mint {at_pause}; refusals={refusals_at_pause}"
    ));
    assert_eq!(
        at_pause,
        FREE_MINTS,
        "the baseline must be exact — a fourth mint that had already slipped through \
         would make every count below ambiguous; {}",
        log.context()
    );

    // The pause woke the backoff wait, so a regression asks the mint again
    // almost immediately — far inside this window and far sooner than
    // `BACKOFF_STEP` would otherwise have allowed. The gate is empty, so at most
    // one such ask can happen: a regression is one crisp announcement rather
    // than the load-dependent pile of them a starved runner used to produce.
    const QUIET: Duration = Duration::from_secs(2);
    if let Ok(extra) = tokio::time::timeout(QUIET, announced.recv()).await {
        panic!(
            "a paused enrollment must mint nothing: the episode asked the self-enroll \
             mint again (attempt {extra:?}) after the operator stopped it; {}",
            log.context()
        );
    }
    log.record(format!("quiet held: re-mints={}", recovery.calls()));
    assert_eq!(
        recovery.calls(),
        at_pause,
        "and the counter must agree with the gate; {}",
        log.context()
    );
    assert_eq!(
        server.observations(NAME).await.refusals,
        refusals_at_pause,
        "a paused enrollment must also stop dialling the access point; {}",
        log.context()
    );

    let status = {
        let handles = pool.handles();
        let map = handles.read().await;
        map.get(NAME).context("paused handle")?.current_status().await
    };
    log.record(format!("paused status = {status:?}"));
    assert_eq!(
        status.state,
        RuntimeState::Paused,
        "the enrollment must REPORT itself paused — a recovery episode that \
         overwrote the state with `Lost` would leave `ah login status` telling \
         the user their pause did not take; {}",
        log.context()
    );

    // --- The quiet was a decision, not a stall -------------------------------
    //
    // Without this, a task that had died, deadlocked or been starved off the
    // runtime would pass the assertions above for the wrong reason. Resuming
    // must bring the very same task back to the mint, and it does so through the
    // same parked loop head the pause sent it to.
    recovery.allow(64);
    pool.set_state(NAME, ah_enroll_config::EnrollmentState::Active)
        .await
        .context("resume the enrollment")?;
    let resumed = tokio::time::timeout(EPISODE_TIMEOUT, announced.recv())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "a resumed enrollment must go back to the mint, or the quiet above was a \
                 stopped task rather than an honoured pause; {}",
                log.context()
            )
        })?
        .context("the mint gate's channel must stay open across the resume")?;
    log.record(format!("resumed and reached mint {resumed}"));
    assert!(
        resumed > at_pause,
        "the resumed mint must be a NEW one ({resumed} vs {at_pause}); {}",
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_policy_denied_mint_fails_closed_naming_the_policy
// =============================================================================

/// The name an administrator would look up. Carried end to end — from the
/// refusal the recovery returns, through the runtime status, into the line
/// `ah login status` prints.
const WITHHOLDING_POLICY: &str = "no-personal-laptops";

/// A [`RevocationRecovery`] whose mint the tenant's policy withholds, exactly as
/// `POST /api/v1/executors/self-enroll` answers once `executor.self_enroll` is
/// revoked org-wide (`403 self_enroll_forbidden`, body naming the policy).
struct PolicyDeniedRemint {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl RevocationRecovery for PolicyDeniedRemint {
    async fn remint(
        &self,
        _entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(RemintRefusal::PolicyDenied {
            policy: WITHHOLDING_POLICY.to_string(),
            detail: format!(
                "organization policy `{WITHHOLDING_POLICY}` (version 3) withholds \
                 executor.self_enroll for this organization"
            ),
        })
    }
}

/// Fleet Connect M3 verification entry.
///
/// A mint the tenant's policy withholds ends the episode and names the policy.
///
/// Executor-Enrollment.md §2.4.5: "a tenant that does not want personal laptops
/// in its fleet at all revokes `executor.self_enroll` org-wide, and the daemon's
/// self-enrollment then **fails closed with a diagnostic naming the policy** —
/// it does not silently fall back to an unauthenticated local-only mode." Before
/// this, every mint failure was one shape: the episode retried at the 60 s cap
/// for as long as the process lived, so an administrator's org-wide decision was
/// answered with a permanent 1-per-minute stream of refused requests and a
/// diagnostic that said only "re-mint failed".
///
/// Three things are asserted together, because any two without the third would
/// pass on a broken implementation: the mint is asked **once**, the enrollment
/// stops dialling, and the recorded error names the policy.
#[tokio::test(flavor = "multi_thread")]
async fn test_policy_denied_mint_fails_closed_naming_the_policy() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_policy_denied_mint_fails_closed_naming_the_policy");

    const NAME: &str = "policy-denied";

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
    server.revoke_svid_for(NAME).await;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recovery = Arc::new(PolicyDeniedRemint {
        calls: calls.clone(),
    });
    // A deliberately TIGHT re-mint schedule: if the refusal were treated as
    // transient, this test would see a second mint within ~10 ms, so the
    // "asked exactly once" assertion below cannot pass by being slow.
    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: vec![Duration::from_millis(10)],
            cap: Duration::from_millis(10),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    let handles = pool.handles();
    let named_the_policy = wait_until(Duration::from_secs(20), || {
        let handles = handles.clone();
        async move {
            let map = handles.read().await;
            match map.get(NAME) {
                Some(h) => h
                    .current_status()
                    .await
                    .last_error
                    .is_some_and(|err| err.contains(WITHHOLDING_POLICY)),
                None => false,
            }
        }
    })
    .await;
    let status = {
        let map = handles.read().await;
        map.get(NAME).context("policy-denied handle")?.current_status().await
    };
    log.record(format!("status after the policy denial = {status:?}"));
    assert!(
        named_the_policy,
        "§2.4.5 requires the daemon to fail closed with a diagnostic NAMING the \
         policy; `ah login status` would have shown {:?}; {}",
        status.last_error,
        log.context()
    );

    // Asked once, and never again: a policy denial is not a transient failure,
    // and retrying it at the cap forever is what this replaces.
    let refusals_at_terminal = server.observations(NAME).await.refusals;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let calls_now = calls.load(std::sync::atomic::Ordering::SeqCst);
    log.record(format!(
        "mints={calls_now} refusals={} (were {refusals_at_terminal})",
        server.observations(NAME).await.refusals
    ));
    assert_eq!(
        calls_now,
        1,
        "a withheld verb must be asked for exactly once — retrying cannot change \
         the tenant's answer, and this endpoint is per-user rate limited; {}",
        log.context()
    );
    assert_eq!(
        server.observations(NAME).await.refusals,
        refusals_at_terminal,
        "the enrollment must stop its reconnect loop too, rather than dialling an \
         identity nothing will replace; {}",
        log.context()
    );
    assert!(
        status.svid_revoked,
        "the refusal that started the episode is still what the status reports; {}",
        log.context()
    );

    // The diagnostic reaches the surface a user reads. `ah login status` prints
    // this exact line.
    let rendered = ah_cli::enroll::format_enrollment_status_line(
        &ah_cli::enroll::control_protocol::EnrollmentStatus {
            name: NAME.to_string(),
            remote_server: remote.clone(),
            state: ah_cli::enroll::control_protocol::EnrollmentStatusState::Active,
            spawned_secs: 5,
            is_default: true,
            last_error: status.last_error.clone(),
            source: EnrollmentSource::Auto,
            remint_attempts: status.remint_attempts,
            remints_succeeded: status.remints_succeeded,
            ..Default::default()
        },
    );
    log.record(format!("ah login status line: {rendered}"));
    assert!(
        rendered.contains(WITHHOLDING_POLICY),
        "the policy's name must reach the line `ah login status` prints, or the \
         diagnostic exists only in a struct: {rendered}; {}",
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

/// The executor the hub says holds this device's enrollment.
const HOLDING_EXECUTOR: &str = "exec-held-elsewhere";

/// A [`RevocationRecovery`] whose mint the hub refuses because another
/// identity of this device holds the enrollment, as `POST
/// /api/v1/executors/self-enroll` answers with `409 enrollment_already_active`
/// naming that executor.
struct EnrollmentHeldRemint {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl RevocationRecovery for EnrollmentHeldRemint {
    async fn remint(
        &self,
        _entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(RemintRefusal::EnrollmentHeld {
            executor_id: HOLDING_EXECUTOR.to_string(),
        })
    }
}

/// Executor-Enrollment.md §2.4.2, "A device whose enrollment is held
/// elsewhere": a re-mint refused with `409 enrollment_already_active` ends the
/// episode, asks once, stops dialling, and records the executor that holds the
/// device with the remedy. Before, it was transient and retried at the 60 s cap
/// forever (OBS-M16: 1,358 such requests in 3 h; one daemon at attempt 5,677).
#[tokio::test(flavor = "multi_thread")]
async fn test_enrollment_already_active_mint_is_terminal_with_remedy() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_enrollment_already_active_mint_is_terminal_with_remedy");

    const NAME: &str = "enrollment-held";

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
    server.revoke_svid_for(NAME).await;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recovery = Arc::new(EnrollmentHeldRemint {
        calls: calls.clone(),
    });
    // A deliberately TIGHT re-mint schedule: if the refusal were treated as
    // transient, this test would see a second mint within ~10 ms, so the
    // "asked exactly once" assertion below cannot pass by being slow.
    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: vec![Duration::from_millis(10)],
            cap: Duration::from_millis(10),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    let handles = pool.handles();
    let named_the_holder =
        wait_until(Duration::from_secs(20), || {
            let handles = handles.clone();
            async move {
                let map = handles.read().await;
                match map.get(NAME) {
                    Some(h) => h.current_status().await.last_error.is_some_and(|err| {
                        err.contains(HOLDING_EXECUTOR) && err.contains("revoke")
                    }),
                    None => false,
                }
            }
        })
        .await;
    let status = {
        let map = handles.read().await;
        map.get(NAME).context("enrollment-held handle")?.current_status().await
    };
    log.record(format!("status after the held refusal = {status:?}"));
    assert!(
        named_the_holder,
        "§2.4.2 requires the diagnostic to name the executor holding this device \
         and the remedy; `ah login status` would have shown {:?}; {}",
        status.last_error,
        log.context()
    );

    // Asked once, and never again: the hub answers the same 409 for as long as
    // the other identity is valid.
    let refusals_at_terminal = server.observations(NAME).await.refusals;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let calls_now = calls.load(std::sync::atomic::Ordering::SeqCst);
    log.record(format!(
        "mints={calls_now} refusals={} (were {refusals_at_terminal})",
        server.observations(NAME).await.refusals
    ));
    assert_eq!(
        calls_now,
        1,
        "a held enrollment must be asked for exactly once — retrying cannot change \
         the hub's answer, and this endpoint is per-user rate limited; {}",
        log.context()
    );
    assert_eq!(
        server.observations(NAME).await.refusals,
        refusals_at_terminal,
        "the enrollment must stop its reconnect loop too, rather than dialling an \
         identity nothing will replace; {}",
        log.context()
    );
    assert!(
        status.svid_revoked,
        "the refusal that started the episode is still what the status reports; {}",
        log.context()
    );

    // The diagnostic reaches the surface a user reads. `ah login status` prints
    // this exact line.
    let rendered = ah_cli::enroll::format_enrollment_status_line(
        &ah_cli::enroll::control_protocol::EnrollmentStatus {
            name: NAME.to_string(),
            remote_server: remote.clone(),
            state: ah_cli::enroll::control_protocol::EnrollmentStatusState::Active,
            spawned_secs: 5,
            is_default: true,
            last_error: status.last_error.clone(),
            source: EnrollmentSource::Auto,
            remint_attempts: status.remint_attempts,
            remints_succeeded: status.remints_succeeded,
            ..Default::default()
        },
    );
    log.record(format!("ah login status line: {rendered}"));
    assert!(
        rendered.contains(HOLDING_EXECUTOR),
        "the holding executor must reach the line `ah login status` prints: \
         {rendered}; {}",
        log.context()
    );

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_enroll_status_reports_remint_activity
// =============================================================================

/// Fleet Connect M3 verification entry.
///
/// `ah login status` reports re-mint activity, so "this machine is not
/// connected" can be told apart from "this machine is not even trying".
///
/// The two counters live on the pool's runtime status, and until now stopped
/// there: `snapshot_status` did not carry them and no renderer printed them, so
/// `remint_attempts`' own doc comment — which claimed it was surfaced — was
/// false of the code. The three states a user needs to distinguish are all here:
/// **no attempt** (nothing to report), **attempted and succeeded** (the identity
/// was replaced and the server still refused it, which is the §6.7.1 loop), and
/// the arithmetic between them.
///
/// The counters are read out of the real [`DaemonState::snapshot_status`] the
/// control socket answers `ah login status` with — not off the handle — because
/// the gap this closes was precisely between the handle and the snapshot.
///
/// [`DaemonState::snapshot_status`]: ah_cli::server::enrollment_agent::DaemonState::snapshot_status
#[tokio::test(flavor = "multi_thread")]
async fn test_enroll_status_reports_remint_activity() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_enroll_status_reports_remint_activity");

    const NAME: &str = "reminting";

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
    server.revoke_svid_for(NAME).await;

    let recovery = Arc::new(CountingRemint::ungated(
        ca.clone(),
        connector.clone(),
        server.addr(),
    ));
    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: vec![Duration::from_millis(50)],
            cap: Duration::from_millis(50),
        });
    let state = ah_cli::server::enrollment_agent::DaemonState::new_with_config(config);
    let remote = format!("https://{}", server.addr());
    state.pool.start(&registry_with(vec![entry(NAME, &remote)])).await;

    let reported = wait_until(Duration::from_secs(20), || {
        let state = &state;
        async move {
            state.snapshot_status().await.iter().any(|row| {
                row.name == NAME && row.remint_attempts >= 2 && row.remints_succeeded >= 2
            })
        }
    })
    .await;
    let rows = state.snapshot_status().await;
    let row = rows
        .iter()
        .find(|row| row.name == NAME)
        .cloned()
        .context("the enrollment must appear in the status snapshot")?;
    log.record(format!(
        "snapshot: attempts={} succeeded={}",
        row.remint_attempts, row.remints_succeeded
    ));
    assert!(
        reported,
        "the status snapshot the control socket answers `ah login status` with must \
         carry re-mint activity; got attempts={} succeeded={}; {}",
        row.remint_attempts,
        row.remints_succeeded,
        log.context()
    );
    assert_eq!(
        row.remint_attempts as u64,
        row.remints_succeeded,
        "every re-mint in this fixture succeeds, so the two counters must agree — a \
         divergence here means one of them is not being carried; {}",
        log.context()
    );

    let rendered = ah_cli::enroll::format_enrollment_status_line(&row);
    log.record(format!("ah login status line: {rendered}"));
    assert!(
        rendered.contains(&format!("remint-attempts={}", row.remint_attempts))
            && rendered.contains(&format!("remints-succeeded={}", row.remints_succeeded)),
        "re-mint activity must reach the line `ah login status` prints: {rendered}; {}",
        log.context()
    );

    // A quiet enrollment says nothing: a column of zeroes on every healthy row
    // would bury the one row that is struggling.
    let quiet = ah_cli::enroll::control_protocol::EnrollmentStatus {
        remint_attempts: 0,
        remints_succeeded: 0,
        ..row.clone()
    };
    let quiet_line = ah_cli::enroll::format_enrollment_status_line(&quiet);
    assert!(
        !quiet_line.contains("remint-attempts="),
        "an enrollment that has never re-minted must not report re-mint activity: \
         {quiet_line}; {}",
        log.context()
    );

    state.pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}

// =============================================================================
// test_remint_episode_does_not_disturb_a_sibling_enrollment
// =============================================================================

/// Fleet Connect M3 verification entry.
///
/// §6.7.1's scoping rule, in the **recovering** configuration.
///
/// `test_revocation_of_one_enrollment_spares_the_others` covers the
/// non-recovering pool, where the refused enrollment simply stops. That is the
/// quiet case. The loud one is this: a pool WITH a `RevocationRecovery`
/// installed, where the refused enrollment neither stops nor idles — it mints,
/// re-dials, is refused, backs off and mints again, indefinitely. Every one of
/// those steps touches the registry lock, the connector and the pool's shared
/// handle map, which are exactly the things a sibling's live connection also
/// depends on.
///
/// Scoping is structurally guaranteed here — the episode lives inside one task —
/// but a structure nothing exercises is a claim, and both existing recovering
/// tests run a single enrollment, so the claim had no witness. The sibling's
/// `stable_id` (its QUIC connection identity) and its heartbeat counter are the
/// two observations that would move if the episode leaked: a reconnect changes
/// the id, and a stalled task stops the heartbeats.
#[tokio::test(flavor = "multi_thread")]
async fn test_remint_episode_does_not_disturb_a_sibling_enrollment() -> Result<()> {
    ah_connectivity::install_default_crypto_provider();
    let log = TestLog::create("test_remint_episode_does_not_disturb_a_sibling_enrollment");

    const REMINTING: &str = "reminting-laptop";
    const SIBLING: &str = "steady-prod";

    let ca = Arc::new(generate_test_ca());
    let server = MockAccessPoint::spawn(&ca).await?;
    let connector = Arc::new(TestConnector::new(ca.cert.der().to_vec()));
    for name in [REMINTING, SIBLING] {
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

    let recovery = Arc::new(CountingRemint::ungated(
        ca.clone(),
        connector.clone(),
        server.addr(),
    ));
    let config = pool_config(connector.clone())
        .with_revocation_recovery(recovery.clone())
        .with_remint_backoff(BackoffPolicy {
            schedule: vec![Duration::from_millis(50), Duration::from_millis(100)],
            cap: Duration::from_millis(100),
        });
    let pool = EnrollmentPool::new(config);
    let remote = format!("https://{}", server.addr());
    pool.start(&registry_with(vec![
        entry(REMINTING, &remote),
        entry(SIBLING, &remote),
    ]))
    .await;

    // Both connected, and both acknowledged BY THE ACCESS POINT, before anything
    // is revoked — `Available` alone is published before the Hello is answered.
    let handles = pool.handles();
    for name in [REMINTING, SIBLING] {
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
            "{name} must be connected before the revocation; {}",
            log.context()
        );
        assert!(
            wait_until(Duration::from_secs(10), || {
                let server = &server;
                async move { server.observations(name).await.hellos >= 1 }
            })
            .await,
            "the access point must have answered {name}'s Hello; {}",
            log.context()
        );
    }

    // The sibling's running session, and the connection identity it is carried
    // on. `EnrollmentPool::tear_down` DELETES the activity row, so its survival
    // is a real assertion about the sibling's task rather than about a counter
    // nobody would have touched.
    {
        let activity = pool.activity();
        let map = activity.read().await;
        let row = map.get(SIBLING).context("the sibling has an activity row")?;
        row.lock().await.open_sessions += 1;
    }
    let sibling_stable_id = {
        let map = handles.read().await;
        map.get(SIBLING).context("sibling handle")?.current_status().await.stable_id
    };
    assert!(
        sibling_stable_id.is_some(),
        "the sibling must have a live QUIC connection id to compare against; {}",
        log.context()
    );
    let sibling_hellos_before = server.observations(SIBLING).await.hellos;
    let sibling_heartbeats_before = server.observations(SIBLING).await.heartbeats;

    // --- One identity is revoked, and its owner re-mints, and re-mints --------
    server.revoke_svid_for(REMINTING).await;
    server.close_connections_for(REMINTING).await;

    let episode_running = wait_until(Duration::from_secs(20), || {
        let recovery = recovery.clone();
        async move { recovery.calls() >= 3 }
    })
    .await;
    log.record(format!(
        "re-mints during the episode: {}; refusals={}",
        recovery.calls(),
        server.observations(REMINTING).await.refusals
    ));
    assert!(
        episode_running,
        "the episode must really be running — repeatedly minting, dialling and \
         being refused — or the sibling is not being disturbed by anything; \
         observed {} re-mints; {}",
        recovery.calls(),
        log.context()
    );

    // --- …and the sibling is demonstrably undisturbed -------------------------
    let sibling_status = {
        let map = handles.read().await;
        map.get(SIBLING).context("sibling handle")?.current_status().await
    };
    log.record(format!("sibling status = {sibling_status:?}"));
    assert_eq!(
        sibling_status.state,
        RuntimeState::Available,
        "the sibling must still be Available while the other enrollment re-mints; {}",
        log.context()
    );
    assert_eq!(
        sibling_status.stable_id,
        sibling_stable_id,
        "the sibling must keep the SAME QUIC connection — a reconnect would have \
         aborted its running session, which is what §6.7.1 forbids; {}",
        log.context()
    );
    assert_eq!(
        server.observations(SIBLING).await.hellos,
        sibling_hellos_before,
        "the sibling must not have re-handshaked; {}",
        log.context()
    );
    assert_eq!(
        server.observations(SIBLING).await.refusals,
        0,
        "the sibling's identity was never refused; {}",
        log.context()
    );
    assert_eq!(
        sibling_status.remint_attempts,
        0,
        "one enrollment's re-mint episode must not be recorded against another; {}",
        log.context()
    );
    assert!(
        !sibling_status.svid_revoked,
        "one enrollment's revocation must not be recorded against another; {}",
        log.context()
    );

    // Heartbeats are still PROGRESSING, not merely non-zero: a sibling whose
    // task had been starved by the episode would look identical to a healthy one
    // on every counter above.
    let still_beating = wait_until(Duration::from_secs(10), || {
        let server = &server;
        async move { server.observations(SIBLING).await.heartbeats > sibling_heartbeats_before + 2 }
    })
    .await;
    assert!(
        still_beating,
        "the sibling must still be heartbeating on its original connection \
         (before={sibling_heartbeats_before}, now={}); {}",
        server.observations(SIBLING).await.heartbeats,
        log.context()
    );

    // Its running session survived with it.
    {
        let activity = pool.activity();
        let map = activity.read().await;
        let row = map.get(SIBLING).with_context(|| {
            format!(
                "the sibling's activity row must survive — its absence means the pool \
                 tore the enrollment down; {}",
                log.context()
            )
        })?;
        assert_eq!(
            row.lock().await.open_sessions,
            1,
            "the sibling's running session must survive the other enrollment's \
             re-mint episode; {}",
            log.context()
        );
    }

    pool.shutdown().await;
    server.shutdown().await;
    Ok(())
}
