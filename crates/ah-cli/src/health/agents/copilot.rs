// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Copilot CLI health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Copilot CLI health status
pub async fn check_copilot_health() -> Option<AgentHealthStatus> {
    debug!("Starting Copilot CLI health check");
    let copilot_agent = ah_agents::copilot_cli();

    // Use structured status function
    let copilot_status = copilot_agent.get_copilot_status().await;

    let mut status = AgentHealthStatus::new("Copilot CLI")
        .with_availability(copilot_status.available, copilot_status.version)
        .with_auth(
            copilot_status.authenticated,
            copilot_status.auth_method,
            copilot_status.auth_source,
        );

    if let Some(error) = copilot_status.error {
        debug!(error = %error, "Copilot CLI health check encountered error");
        status = status.with_error(error);
    }

    if !copilot_status.authenticated && copilot_status.available {
        debug!("Copilot CLI is available but not authenticated");
        status = status.with_note("Try setting GH_TOKEN or GITHUB_TOKEN environment variable");
    } else if copilot_status.authenticated {
        debug!("Copilot CLI is authenticated");
    }

    Some(status)
}
