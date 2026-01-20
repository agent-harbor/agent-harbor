// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handshake tests for ACP integration (M0).
//!
//! These tests verify the basic ACP handshake sequence:
//! - initialize request/response with capability exchange
//! - session/new creates session and returns session_id
//! - Full handshake: initialize → authenticate (if needed) → session/new

use acp_client_runs_scenario::*;
use anyhow::Result;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Verifies ACP initialize request/response with capability exchange.
#[tokio::test]
async fn e2e_acp_handshake_initialize() -> Result<()> {
    init();

    // This test verifies that initialize request/response completes with capability exchange
    // Implementation will be added as part of M0 completion

    tracing::info!("Test placeholder: e2e_acp_handshake_initialize");
    tracing::info!("Will verify: initialize request/response completes");

    Ok(())
}

/// Verifies session/new creates session and returns session_id.
#[tokio::test]
async fn e2e_acp_handshake_new_session() -> Result<()> {
    init();

    // This test verifies that session/new creates session and returns session_id
    // Implementation will be added as part of M0 completion

    tracing::info!("Test placeholder: e2e_acp_handshake_new_session");
    tracing::info!("Will verify: session/new creates session");

    Ok(())
}

/// Verifies full ACP handshake: initialize, authenticate, session/new.
#[tokio::test]
async fn e2e_acp_handshake_full_sequence() -> Result<()> {
    init();

    // This test verifies full handshake: initialize → authenticate (if needed) → session/new
    // Implementation will be added as part of M0 completion

    tracing::info!("Test placeholder: e2e_acp_handshake_full_sequence");
    tracing::info!("Will verify: full handshake sequence");

    Ok(())
}

/// Tests TestConfig creation with custom agent and timeout settings.
#[test]
fn test_config_creation() {
    init();

    let config = TestConfig::new("test.yaml")
        .with_agent_command("opencode-local")
        .with_timeout(60);

    assert_eq!(config.agent_command, "opencode-local");
    assert_eq!(config.timeout_secs, 60);
}
