// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Codex health status
pub async fn check_codex_health() -> Option<AgentHealthStatus> {
    debug!("Starting Codex CLI health check");
    let codex_agent = ah_agents::codex();

    // Use structured status function
    let codex_status = codex_agent.get_codex_status().await;

    let mut status = AgentHealthStatus::new("Codex CLI")
        .with_availability(codex_status.available, codex_status.version)
        .with_auth(
            codex_status.authenticated,
            codex_status.auth_method,
            codex_status.auth_source,
        );

    if let Some(error) = codex_status.error {
        debug!(error = %error, "Codex CLI health check encountered error");
        status = status.with_error(error);
    }

    if !codex_status.authenticated && codex_status.available {
        debug!("Codex CLI is available but not authenticated");
        status = status.with_note(
            "Try setting OPENAI_API_KEY environment variable or logging in with Codex auth",
        );
    } else if codex_status.authenticated {
        debug!("Codex CLI is authenticated");
    }

    Some(status)
}
