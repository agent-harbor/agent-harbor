// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp CLI health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Amp CLI health status
pub async fn check_amp_health() -> Option<AgentHealthStatus> {
    debug!("Starting Amp CLI health check");
    let amp_agent = ah_agents::amp();

    // Use structured status function
    let amp_status = amp_agent.get_amp_status().await;

    let mut status = AgentHealthStatus::new("Amp CLI")
        .with_availability(amp_status.available, amp_status.version)
        .with_auth(
            amp_status.authenticated,
            amp_status.auth_method,
            amp_status.auth_source,
        );

    if let Some(error) = amp_status.error {
        debug!(error = %error, "Amp CLI health check encountered error");
        status = status.with_error(error);
    }

    if amp_status.authenticated {
        debug!("Amp CLI is authenticated");
    } else if amp_status.available {
        debug!("Amp CLI is available but not authenticated");
    }

    Some(status)
}
