// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent health check implementations

mod amp;
mod claude;
mod codex;
mod copilot;
mod cursor;
mod gemini;

pub use amp::check_amp_health;
pub use claude::check_claude_health;
pub use codex::check_codex_health;
pub use copilot::check_copilot_health;
pub use cursor::check_cursor_health;
pub use gemini::check_gemini_health;

use crate::health::types::AgentHealthStatus;
use tracing::{debug, info, warn};

/// Collect health status for all supported agents based on configuration
pub async fn collect_agent_health(supported_agents: Option<&[String]>) -> Vec<AgentHealthStatus> {
    let mut agent_statuses = Vec::new();

    // Determine which agents to check
    let agents_to_check = get_agents_to_check(supported_agents);
    debug!(agents_to_check = ?agents_to_check, "Collecting health status for agents");

    // Check each requested agent type
    for agent_type in agents_to_check {
        debug!(agent_type = %agent_type, "Checking agent health");
        match agent_type.as_str() {
            "cursor" => {
                if let Some(status) = check_cursor_health().await {
                    debug!(
                        agent = "cursor",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Cursor health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            "codex" => {
                if let Some(status) = check_codex_health().await {
                    debug!(
                        agent = "codex",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Codex health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            "claude" => {
                if let Some(status) = check_claude_health().await {
                    debug!(
                        agent = "claude",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Claude health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            "copilot" => {
                if let Some(status) = check_copilot_health().await {
                    debug!(
                        agent = "copilot",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Copilot health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            "gemini" => {
                if let Some(status) = check_gemini_health().await {
                    debug!(
                        agent = "gemini",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Gemini health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            "amp" => {
                if let Some(status) = check_amp_health().await {
                    debug!(
                        agent = "amp",
                        available = status.available,
                        authenticated = status.authenticated,
                        "Amp health check completed"
                    );
                    agent_statuses.push(status);
                }
            }
            _ => {
                // Unknown agent type - create a status indicating this
                warn!(agent_type = %agent_type, "Unknown agent type requested");
                agent_statuses.push(
                    AgentHealthStatus::new(format!("{} (unknown)", agent_type))
                        .with_error("Unknown agent type"),
                );
            }
        }
    }

    info!(
        total_agents = agent_statuses.len(),
        "Agent health collection completed"
    );
    agent_statuses
}

/// Determine which agents to check based on configuration
fn get_agents_to_check(supported_agents: Option<&[String]>) -> Vec<String> {
    if let Some(agents) = supported_agents {
        // If specific agents are requested, check those
        agents.to_vec()
    } else {
        // Default: check all known agents
        vec![
            "cursor".to_string(),
            "codex".to_string(),
            "claude".to_string(),
            "copilot".to_string(),
            "gemini".to_string(),
            "amp".to_string(),
        ]
    }
}
