// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which enrollments hold the per-user daemon up past its idle timer
//! (Auto-Daemonization.md §_Activity and idle shutdown_): one whose connection
//! loop still runs and is not paused. A paused enrollment and one whose loop
//! has ended for good do not.
//!
//! The connector is a stub that never reaches a server, and that is the
//! point, not a shortcut: the hold depends only on the pool's own task
//! lifecycle (retrying, paused, terminal), which the real supervisor drives
//! from the connector's answers. A stub that fails every dial, reporting the
//! failure either as a revoked identity (terminal, with no recovery installed)
//! or as a transient error (retry), drives the real supervisor down both
//! paths without a server, a CA or a network.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, PoolConfig,
};
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState};
use async_trait::async_trait;

/// Fails every dial. `revoked` makes the failure a refused identity, which a
/// pool without a revocation recovery treats as terminal.
struct FailingConnector {
    revoked: bool,
    /// How long each dial takes before it fails, so a test can observe the
    /// enrollment while its first attempt is still in flight.
    dial_time: Duration,
}

#[async_trait]
impl Connector for FailingConnector {
    async fn connect(&self, _entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        tokio::time::sleep(self.dial_time).await;
        anyhow::bail!("stub connector: the server is not there")
    }

    fn last_error_is_revoked(&self) -> bool {
        self.revoked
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

async fn pool_with(revoked: bool, dial_time: Duration, name: &str) -> EnrollmentPool {
    let config = PoolConfig::new(Arc::new(FailingConnector { revoked, dial_time }))
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests());
    let pool = EnrollmentPool::new(config);
    pool.start(&EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: None,
        enrollments: vec![auto_entry(name)],
    })
    .await;
    pool
}

async fn becomes(pool: &EnrollmentPool, expected: bool, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if pool.has_active_enrollment().await == expected {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    pool.has_active_enrollment().await == expected
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn an_empty_pool_holds_nothing() {
    let pool = EnrollmentPool::new(PoolConfig::new(Arc::new(FailingConnector {
        revoked: false,
        dial_time: Duration::ZERO,
    })));
    assert!(!pool.has_active_enrollment().await);
}

/// A loop that keeps retrying (the machine is offline) holds the daemon up;
/// pausing it releases the hold.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_retrying_enrollment_holds_until_it_is_paused() {
    let pool = pool_with(false, Duration::ZERO, "retrying").await;
    // Several tight-backoff rounds: still retrying, still holding.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        pool.has_active_enrollment().await,
        "a reconnecting enrollment keeps the machine in the fleet, so it holds"
    );
    pool.set_state("retrying", EnrollmentState::Paused)
        .await
        .expect("the enrollment is in the pool");
    assert!(
        becomes(&pool, false, Duration::from_secs(5)).await,
        "a paused enrollment does not hold the daemon up"
    );
    pool.shutdown().await;
}

/// A loop that has ended for good (its identity refused, no recovery) leaves
/// its handle behind but no longer holds the daemon up.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_terminal_enrollment_does_not_hold() {
    // The first dial takes a second, so the enrollment is observed while its
    // loop still runs: it holds then, which is what makes the release below
    // the loop ending and not an enrollment that never held.
    let pool = pool_with(true, Duration::from_secs(1), "terminal").await;
    assert!(
        pool.has_active_enrollment().await,
        "an enrollment whose first dial is still in flight holds the daemon up"
    );
    assert!(
        becomes(&pool, false, Duration::from_secs(10)).await,
        "an enrollment whose loop has ended must not hold the daemon up forever"
    );
    assert_eq!(
        pool.list().await.len(),
        1,
        "the terminal enrollment's handle is still listed; only its task ended"
    );
    pool.shutdown().await;
}
