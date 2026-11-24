// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression: the enrollment pool's QUIC dial must be bounded, so a handshake
//! that is never answered becomes a failed attempt instead of a parked task
//! (`issues/2026-11-16-the-enrollment-pools-quic-dial-is-unbounded-so-an-unanswered-handshake-never-retries.org`).
//!
//! Observed on the M13 two-machine gate: host B logged `attempting QUIC
//! connect attempt=1`, loaded its TLS materials, and then logged nothing for
//! the remaining 180 s — neither the success arm's "QUIC connection up" nor
//! the failure arm's "connect attempt failed; will back off". Every outcome of
//! `Connector::connect` is logged, so a call that logs neither has not
//! returned; the §6.7.1 backoff, the `Lost` state and the recorded error all
//! live *after* that await, which is why there was never an `attempt=2`.
//!
//! The connector here reproduces exactly that: a dial that never returns. It
//! is a stub rather than a real unanswered handshake on purpose — the defect
//! is in the supervisor's own liveness, not in QUIC, and the supervisor cannot
//! tell a server that drops the handshake packets from a connector that never
//! finishes. Driving the real supervisor loop with a future that never
//! resolves tests the one thing the gate found missing, with no server, CA or
//! network involved.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_cli::enroll::control_protocol::EnrollmentConnection;
use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, PoolConfig,
};
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState};
use async_trait::async_trait;

/// A dial that is entered and never returns, as host B's was. The counter is
/// what distinguishes the fix from the defect: an unbounded supervisor enters
/// it exactly once and stays there.
struct HangingConnector {
    entries: Arc<AtomicUsize>,
}

#[async_trait]
impl Connector for HangingConnector {
    async fn connect(&self, _entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        self.entries.fetch_add(1, Ordering::SeqCst);
        // The unanswered handshake: quinn is still waiting for a server that
        // will not reply, so the future is pending for as long as it is polled.
        std::future::pending::<()>().await;
        unreachable!("a pending future never resolves")
    }
}

fn auto_entry(name: &str) -> EnrollmentEntry {
    EnrollmentEntry {
        name: name.to_string(),
        remote_server: "https://fleet.invalid".to_string(),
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
        source: EnrollmentSource::Auto,
        last_error: None,
        operations_config: None,
    }
}

/// The dial timeout used here is far below production's 30 s so the test
/// finishes in well under a second per attempt, and still well above the
/// backoff below, so a later attempt is the timeout firing and not the
/// schedule outrunning it.
const TEST_DIAL_TIMEOUT: Duration = Duration::from_millis(250);

/// A flat, deliberately *visible* backoff, rather than
/// [`BackoffPolicy::tight_for_tests`]. The enrollment is only `Lost` between
/// the abandoned dial and the next one, and the tight schedule's first step is
/// 10 ms — shorter than any poll a test can reasonably run, so the state this
/// test is about would be missed for reasons that have nothing to do with the
/// fix. 150 ms is long enough to observe and short enough to keep three
/// attempts inside a second.
fn visible_backoff() -> BackoffPolicy {
    BackoffPolicy {
        schedule: vec![Duration::from_millis(150)],
        cap: Duration::from_millis(150),
    }
}

async fn hanging_pool(entries: Arc<AtomicUsize>, name: &str) -> EnrollmentPool {
    let config = PoolConfig::new(Arc::new(HangingConnector { entries }))
        .with_backoff(visible_backoff())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests())
        .with_connect_timeout(TEST_DIAL_TIMEOUT);
    let pool = EnrollmentPool::new(config);
    pool.start(&EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: None,
        enrollments: vec![auto_entry(name)],
    })
    .await;
    pool
}

/// What the pool was seen doing over the whole observation window.
///
/// `Lost` holds only between an abandoned dial and the next one, while
/// `attempt` is bumped in the same write-lock block that sets `Connecting` —
/// so the two can never be read from one snapshot, and a test that polls for
/// the counter and then asserts on the state asserts on the wrong instant.
/// Accumulating over the window asks what it should: did the supervisor retry,
/// and did it report the failure while it waited?
struct Observed {
    attempts: u32,
    saw_lost: bool,
    last_error: Option<String>,
}

/// Polls `name`'s status until it has retried `attempts` times and has been
/// seen `Lost`, or `within` elapses. Returns what was seen either way, so a
/// failing assertion can report what the pool actually said.
async fn observe(pool: &EnrollmentPool, name: &str, within: Duration, attempts: u32) -> Observed {
    let deadline = Instant::now() + within;
    let mut seen = Observed {
        attempts: 0,
        saw_lost: false,
        last_error: None,
    };
    loop {
        if let Some(status) = pool.snapshot_status().await.into_iter().find(|s| s.name == name) {
            seen.attempts = seen.attempts.max(status.attempt);
            seen.saw_lost |= status.connection == Some(EnrollmentConnection::Lost);
            if status.last_error.is_some() {
                seen.last_error = status.last_error;
            }
            if seen.attempts >= attempts && seen.saw_lost {
                return seen;
            }
        }
        if Instant::now() >= deadline {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A dial that never returns must be abandoned and retried, not waited on
/// forever.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_dial_that_never_returns_is_abandoned_and_retried() {
    let entries = Arc::new(AtomicUsize::new(0));
    let pool = hanging_pool(Arc::clone(&entries), "hanging").await;

    // Three abandoned dials and their backoffs come to about 1.2 s; ten
    // seconds is room for a loaded machine, and a pass still returns as soon
    // as the third attempt is seen.
    let seen = observe(&pool, "hanging", Duration::from_secs(10), 3).await;

    assert!(
        seen.attempts >= 3,
        "a dial that never returns must be abandoned and retried; the pool reached \
         attempt {} with last_error {:?}",
        seen.attempts,
        seen.last_error
    );
    assert!(
        entries.load(Ordering::SeqCst) >= 3,
        "each retry must enter the connector again; it was entered {} times",
        entries.load(Ordering::SeqCst)
    );

    // The operator has to be able to tell a timed-out dial from a refused one:
    // `ah login status` shows this string, and "nothing reported" was the
    // whole trouble on the gate.
    let last_error = seen
        .last_error
        .as_deref()
        .expect("an abandoned dial is a failed attempt, and a failed attempt records why");
    assert!(
        last_error.contains("did not complete within"),
        "the recorded error must say the dial timed out, not just that it failed: {last_error}"
    );
    assert!(
        seen.saw_lost,
        "while it waits out the backoff the enrollment is Lost, as it is after any failed \
         dial; it was never seen in that state"
    );

    pool.shutdown().await;
}
