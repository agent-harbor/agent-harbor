// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Gemini CLI health status
pub async fn check_gemini_health() -> Option<AgentHealthStatus> {
    debug!("Starting Gemini CLI health check");
    let gemini_agent = ah_agents::gemini();

    // Use structured status function
    let gemini_status = gemini_agent.get_gemini_status().await;

    let mut status = AgentHealthStatus::new("Gemini CLI")
        .with_availability(gemini_status.available, gemini_status.version)
        .with_auth(
            gemini_status.authenticated,
            gemini_status.auth_method,
            gemini_status.auth_source,
        );

    if let Some(error) = gemini_status.error {
        debug!(error = %error, "Gemini CLI health check encountered error");
        status = status.with_error(error);
    }

    if gemini_status.authenticated {
        debug!("Gemini CLI is authenticated");
    } else if gemini_status.available {
        debug!("Gemini CLI is available but not authenticated");
    }

    Some(status)
}
