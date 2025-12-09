// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor CLI health check implementation

use crate::health::types::AgentHealthStatus;
use tracing::debug;

/// Get Cursor CLI health status
pub async fn check_cursor_health() -> Option<AgentHealthStatus> {
    debug!("Starting Cursor CLI health check");
    let cursor_agent = ah_agents::cursor_cli();

    // Use structured status function; get_cursor_status has internal timeout of 1500ms
    let cursor_status = cursor_agent.get_cursor_status().await;

    let mut status = AgentHealthStatus::new("Cursor CLI")
        .with_availability(cursor_status.available, cursor_status.version)
        .with_auth(
            cursor_status.authenticated,
            cursor_status.auth_method,
            cursor_status.auth_source,
        );

    if let Some(error) = cursor_status.error {
        debug!(error = %error, "Cursor CLI health check encountered error");
        status = status.with_error(error);
    }

    if cursor_status.authenticated {
        debug!("Cursor CLI is authenticated");
        status = status.with_note("This is a session token, not necessarily a Cursor API key");
    } else if cursor_status.available {
        debug!("Cursor CLI is available but not authenticated");
        status = status.with_note("Not logged in (no access token found)");
    }

    Some(status)
}
