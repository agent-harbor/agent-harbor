// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for the onboarding wizard.
//!
//! Reuses the same detection logic that powers `ah health` to identify
//! installed terminal multiplexers and agent tools. All diagnostic output
//! is routed through `tracing` so it ends up in log files rather than
//! polluting the interactive wizard UI.

use crate::health::agents;
use crate::health::terminal;
use std::collections::HashMap;
use tracing::debug;

// ---------------------------------------------------------------------------
// Multiplexer detection
// ---------------------------------------------------------------------------

/// A terminal multiplexer detected on the local system.
#[derive(Debug, Clone)]
pub struct DetectedMultiplexer {
    /// Canonical identifier used in configuration (e.g. "tmux", "zellij", "screen").
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Version string when available.
    pub version: Option<String>,
    /// Whether the multiplexer binary is installed and functional.
    pub available: bool,
}

/// Detect all supported terminal multiplexers and their availability.
///
/// Delegates to the same routines used by `ah health` so detection semantics
/// stay in sync.
pub fn detect_multiplexers() -> Vec<DetectedMultiplexer> {
    debug!("Detecting installed terminal multiplexers for onboarding");
    let status_map: HashMap<String, String> = terminal::get_multiplexer_status();

    // Maintain a stable presentation order.
    let ordered_ids = ["tmux", "zellij", "screen"];

    ordered_ids
        .iter()
        .map(|&id| {
            let raw_status = status_map.get(id).cloned().unwrap_or_default();
            let (available, version) = parse_multiplexer_status(&raw_status);
            DetectedMultiplexer {
                id: id.to_string(),
                display_name: display_name_for_multiplexer(id),
                version,
                available,
            }
        })
        .collect()
}

/// Parse the status string produced by the health module's multiplexer checks.
///
/// Format is either `"available"`, `"available:<version>"`, `"not_available"`,
/// or `"failed_to_initialize"`.
fn parse_multiplexer_status(raw: &str) -> (bool, Option<String>) {
    if let Some(version) = raw.strip_prefix("available:") {
        (true, Some(version.to_string()))
    } else if raw == "available" {
        (true, None)
    } else {
        (false, None)
    }
}

/// Map a multiplexer identifier to a human-friendly display name.
fn display_name_for_multiplexer(id: &str) -> String {
    match id {
        "tmux" => "tmux".to_string(),
        "zellij" => "Zellij".to_string(),
        "screen" => "GNU Screen".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Agent detection
// ---------------------------------------------------------------------------

/// An agent tool detected on the local system.
#[derive(Debug, Clone)]
pub struct DetectedAgent {
    /// Canonical identifier stored in configuration (e.g. "claude-code", "codex").
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Version string when available.
    pub version: Option<String>,
    /// Whether the agent binary is installed and runnable.
    pub available: bool,
    /// Whether the agent is authenticated (has valid credentials).
    pub authenticated: bool,
}

/// Detect all supported agents and their availability/auth status.
///
/// Uses the same per-agent health checks that power `ah health`. The list of
/// agents matches the spec: claude-code, codex, copilot, gemini, opencode, amp.
pub async fn detect_agents() -> Vec<DetectedAgent> {
    debug!("Detecting installed agents for onboarding");

    // The health module checks these agent keys (the order here defines wizard order).
    let health_agents: &[&str] = &["claude", "codex", "copilot", "gemini", "amp"];

    let health_statuses = agents::collect_agent_health(Some(
        &health_agents.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    ))
    .await;

    // Build lookup by normalised name prefix (e.g. "Claude CLI" → "claude")
    let mut detected: Vec<DetectedAgent> = Vec::new();
    for status in &health_statuses {
        let (id, display) = match normalise_agent_name(&status.name) {
            Some(pair) => pair,
            None => continue,
        };
        detected.push(DetectedAgent {
            id,
            display_name: display,
            version: status.version.clone(),
            available: status.available,
            authenticated: status.authenticated,
        });
    }

    // Additionally check opencode via `which` (no dedicated health check yet).
    let opencode_available = which::which("opencode").is_ok();
    detected.push(DetectedAgent {
        id: "opencode".to_string(),
        display_name: "OpenCode".to_string(),
        version: None,
        available: opencode_available,
        authenticated: false, // No auth check available for opencode currently.
    });

    debug!(count = detected.len(), "Agent detection completed");
    detected
}

/// Map the display name used by `AgentHealthStatus` to the canonical (id, display)
/// pair used by the onboarding wizard and the configuration file.
fn normalise_agent_name(health_name: &str) -> Option<(String, String)> {
    // The health module uses names like "Claude CLI", "Codex CLI", etc.
    let lower = health_name.to_lowercase();
    if lower.contains("claude") {
        Some(("claude-code".to_string(), "Claude Code".to_string()))
    } else if lower.contains("codex") {
        Some(("codex".to_string(), "Codex".to_string()))
    } else if lower.contains("copilot") {
        Some(("copilot".to_string(), "Copilot".to_string()))
    } else if lower.contains("gemini") {
        Some(("gemini".to_string(), "Gemini".to_string()))
    } else if lower.contains("opencode") {
        Some(("opencode".to_string(), "OpenCode".to_string()))
    } else if lower.contains("amp") {
        Some(("amp".to_string(), "Amp Code".to_string()))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_multiplexer_status_available_with_version() {
        let (avail, ver) = parse_multiplexer_status("available:3.4a");
        assert!(avail);
        assert_eq!(ver.as_deref(), Some("3.4a"));
    }

    #[test]
    fn test_parse_multiplexer_status_available_no_version() {
        let (avail, ver) = parse_multiplexer_status("available");
        assert!(avail);
        assert!(ver.is_none());
    }

    #[test]
    fn test_parse_multiplexer_status_not_available() {
        let (avail, ver) = parse_multiplexer_status("not_available");
        assert!(!avail);
        assert!(ver.is_none());
    }

    #[test]
    fn test_parse_multiplexer_status_failed() {
        let (avail, ver) = parse_multiplexer_status("failed_to_initialize");
        assert!(!avail);
        assert!(ver.is_none());
    }

    #[test]
    fn test_normalise_agent_name_known_agents() {
        assert_eq!(
            normalise_agent_name("Claude CLI"),
            Some(("claude-code".to_string(), "Claude Code".to_string()))
        );
        assert_eq!(
            normalise_agent_name("Codex CLI"),
            Some(("codex".to_string(), "Codex".to_string()))
        );
        assert_eq!(
            normalise_agent_name("Copilot CLI"),
            Some(("copilot".to_string(), "Copilot".to_string()))
        );
        assert_eq!(
            normalise_agent_name("Gemini CLI"),
            Some(("gemini".to_string(), "Gemini".to_string()))
        );
        assert_eq!(
            normalise_agent_name("Amp CLI"),
            Some(("amp".to_string(), "Amp Code".to_string()))
        );
    }

    #[test]
    fn test_normalise_agent_name_unknown() {
        assert_eq!(normalise_agent_name("Unknown Agent"), None);
    }

    #[test]
    fn test_display_name_for_multiplexer() {
        assert_eq!(display_name_for_multiplexer("tmux"), "tmux");
        assert_eq!(display_name_for_multiplexer("zellij"), "Zellij");
        assert_eq!(display_name_for_multiplexer("screen"), "GNU Screen");
        assert_eq!(display_name_for_multiplexer("other"), "other");
    }
}
