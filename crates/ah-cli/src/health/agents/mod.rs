// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent health check implementations

mod agy;
mod amp;
mod claude;
mod codex;
mod copilot;
mod cursor;
mod gemini;
mod grok;
mod minimax_code;

pub use agy::check_agy_health;
pub use amp::check_amp_health;
pub use claude::check_claude_health;
pub use codex::check_codex_health;
pub use copilot::check_copilot_health;
pub use cursor::check_cursor_health;
pub use gemini::check_gemini_health;
pub use grok::check_grok_health;
pub use minimax_code::check_minimax_code_health;

use crate::health::types::AgentHealthStatus;
use tracing::{debug, info, warn};

/// Collect health status for all supported agents based on configuration.
///
/// Each agent's health probe spawns subprocesses (e.g. `which`, `--version`) and
/// performs filesystem reads, which are independent across agents. Run them
/// concurrently so total wall time tracks the slowest probe rather than the
/// sum of all probes.
pub async fn collect_agent_health(supported_agents: Option<&[String]>) -> Vec<AgentHealthStatus> {
    let agents_to_check = get_agents_to_check(supported_agents);
    debug!(agents_to_check = ?agents_to_check, "Collecting health status for agents");

    let futures = agents_to_check.into_iter().map(|agent_type| async move {
        debug!(agent_type = %agent_type, "Checking agent health");
        let status = match agent_type.as_str() {
            "cursor" => check_cursor_health().await,
            "codex" => check_codex_health().await,
            "claude" => check_claude_health().await,
            "copilot" => check_copilot_health().await,
            "gemini" => check_gemini_health().await,
            "grok" => check_grok_health().await,
            "minimax-code" => check_minimax_code_health().await,
            "amp" => check_amp_health().await,
            "agy" => check_agy_health().await,
            other => {
                warn!(agent_type = %other, "Unknown agent type requested");
                Some(
                    AgentHealthStatus::new(format!("{} (unknown)", other))
                        .with_error("Unknown agent type"),
                )
            }
        };
        // Stamp the stable machine key (the agent type) onto the status so
        // consumers like `discover_agents` can match against preference keys
        // ("claude") rather than the human-facing display name ("Claude CLI").
        status.map(|s| s.with_agent_key(agent_type))
    });

    let agent_statuses: Vec<AgentHealthStatus> =
        futures_util::future::join_all(futures).await.into_iter().flatten().collect();

    for status in &agent_statuses {
        debug!(
            agent = %status.name,
            available = status.available,
            authenticated = status.authenticated,
            "Agent health check completed"
        );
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
        if agents.iter().any(|agent| agent.eq_ignore_ascii_case("none")) {
            return Vec::new();
        }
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
            "grok".to_string(),
            "minimax-code".to_string(),
            "amp".to_string(),
            "agy".to_string(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::get_agents_to_check;

    #[test]
    #[serial_test::parallel(env)]
    fn none_supported_agent_skips_agent_probes() {
        let agents = vec!["none".to_string()];
        assert!(get_agents_to_check(Some(&agents)).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_agent_health_checks_include_grok() {
        let agents = get_agents_to_check(None);
        assert!(
            agents.iter().any(|agent| agent == "grok"),
            "default health agent probes should include Grok Build"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_agent_health_checks_include_minimax_code() {
        let agents = get_agents_to_check(None);
        assert!(
            agents.iter().any(|agent| agent == "minimax-code"),
            "default health agent probes should include MiniMax Code"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_agent_health_checks_include_agy() {
        let agents = get_agents_to_check(None);
        assert!(
            agents.iter().any(|agent| agent == "agy"),
            "default health agent probes should include AntiGravity"
        );
    }
}
