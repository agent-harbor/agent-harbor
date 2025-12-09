// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Claude health status
pub async fn check_claude_health() -> Option<AgentHealthStatus> {
    debug!("Starting Claude CLI health check");
    let claude_agent = ah_agents::claude();

    // Use structured status function
    let claude_status = claude_agent.get_claude_status().await;

    let mut status = AgentHealthStatus::new("Claude CLI")
        .with_availability(claude_status.available, claude_status.version)
        .with_auth(
            claude_status.authenticated,
            claude_status.auth_method,
            claude_status.auth_source,
        );

    if let Some(error) = claude_status.error {
        debug!(error = %error, "Claude CLI health check encountered error");
        status = status.with_error(error);
    }

    if !claude_status.authenticated && claude_status.available {
        debug!("Claude CLI is available but not authenticated");
        status = status.with_note(
            "Try setting ANTHROPIC_API_KEY environment variable or logging in with Claude Code",
        );
    } else if claude_status.authenticated {
        debug!("Claude CLI is authenticated");
    }

    Some(status)
}
