// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An enrollment's `last_error` (what `ah enroll status` and the daemon's
//! status show) is scrubbed of credentials (specs/Fleet-Observability.md
//! FOBS-AREQ4): a hub's refusal may quote the token it was sent.
//!
//! The connector is a stub that fails every dial with a credential in its
//! error text. That is the point, not a shortcut: the scrubbing belongs to the
//! pool's own record of the failure, whatever the connector's error says, and
//! a stub produces that error without a hub, a CA or a network.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::server::enrollment_pool::{
    BackoffPolicy, Connector, EnrollmentPool, HeartbeatPolicy, PoolConfig,
};
use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState};
use async_trait::async_trait;

const LEAKED: &str = "ahps_canary-SERVICE-0123456789";

struct EchoingConnector;

#[async_trait]
impl Connector for EchoingConnector {
    async fn connect(&self, _entry: &EnrollmentEntry) -> anyhow::Result<quinn::Connection> {
        anyhow::bail!("hub refused: credential {LEAKED} is unknown")
    }
}

fn entry(name: &str) -> EnrollmentEntry {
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

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_refusal_quoting_a_token_is_scrubbed_in_the_status() {
    let config = PoolConfig::new(Arc::new(EchoingConnector))
        .with_backoff(BackoffPolicy::tight_for_tests())
        .with_heartbeat(HeartbeatPolicy::tight_for_tests());
    let pool = EnrollmentPool::new(config);
    pool.start(&EnrollmentRegistry {
        version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
        default: None,
        enrollments: vec![entry("echo")],
    })
    .await;

    let deadline = Instant::now() + Duration::from_secs(10);
    let last_error = loop {
        let handles = pool.list().await;
        let (_, handle) = handles.first().expect("the enrollment is in the pool");
        if let Some(error) = handle.current_status().await.last_error {
            break error;
        }
        assert!(Instant::now() < deadline, "no failure was recorded");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    pool.shutdown().await;

    assert!(
        last_error.contains("hub refused"),
        "the text is kept: {last_error}"
    );
    assert!(
        !last_error.contains("ahps_") && !last_error.contains("canary-SERVICE"),
        "the credential is scrubbed: {last_error}"
    );
}
