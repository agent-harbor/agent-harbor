// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for onboarding.
//!
//! Detects installed terminal multiplexers and coding agents to populate
//! the onboarding wizard choices. Reuses multiplexer detection from ah-mux
//! and implements agent detection based on binary availability and credential
//! presence.

use super::types::{DetectedAgent, DetectedMultiplexer};
use ah_mux::{ScreenMultiplexer, TmuxMultiplexer, ZellijMultiplexer};
use ah_mux_core::Multiplexer;
use std::collections::HashMap;
use tracing::debug;

// ---------------------------------------------------------------------------
// Multiplexer detection
// ---------------------------------------------------------------------------

/// Detect all supported terminal multiplexers and their availability.
///
/// Delegates to ah-mux for multiplexer detection, reusing the same logic
/// as `ah health`.
pub fn detect_multiplexers() -> Vec<DetectedMultiplexer> {
    debug!("Detecting installed terminal multiplexers for onboarding");
    let status_map = get_multiplexer_status();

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

/// Get multiplexer status (moved from ah-cli health module).
fn get_multiplexer_status() -> HashMap<String, String> {
    debug!("Checking terminal multiplexer availability");
    let mut multiplexers = HashMap::new();

    multiplexers.insert("tmux".to_string(), get_tmux_status());
    multiplexers.insert("zellij".to_string(), get_zellij_status());
    multiplexers.insert("screen".to_string(), get_screen_status());

    debug!(multiplexers = ?multiplexers, "Multiplexer status check completed");
    multiplexers
}

fn get_tmux_status() -> String {
    match TmuxMultiplexer::new() {
        Ok(mux) => {
            if mux.is_available() {
                mux.version()
                    .map(|v| format!("available:{}", v))
                    .unwrap_or_else(|| "available".to_string())
            } else {
                "not_available".to_string()
            }
        }
        Err(_) => "failed_to_initialize".to_string(),
    }
}

fn get_zellij_status() -> String {
    if which::which("zellij").is_ok() {
        if let Ok(mux) = ZellijMultiplexer::new() {
            mux.version()
                .map(|v| format!("available:{}", v))
                .unwrap_or_else(|| "available".to_string())
        } else {
            "available".to_string()
        }
    } else {
        "not_available".to_string()
    }
}

fn get_screen_status() -> String {
    match ScreenMultiplexer::new() {
        Ok(mux) => {
            if mux.is_available() {
                mux.version()
                    .map(|v| format!("available:{}", v))
                    .unwrap_or_else(|| "available".to_string())
            } else {
                "not_available".to_string()
            }
        }
        Err(_) => "failed_to_initialize".to_string(),
    }
}

/// Parse multiplexer status string.
fn parse_multiplexer_status(raw: &str) -> (bool, Option<String>) {
    if let Some(version) = raw.strip_prefix("available:") {
        (true, Some(version.to_string()))
    } else if raw == "available" {
        (true, None)
    } else {
        (false, None)
    }
}

/// Map multiplexer ID to display name.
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

/// Detect all supported agents and their availability/auth status.
///
/// Checks for agent binaries in PATH and attempts to determine authentication
/// status. This is a simplified version suitable for onboarding - full health
/// checks remain in ah-cli.
pub async fn detect_agents() -> Vec<DetectedAgent> {
    debug!("Detecting installed agents for onboarding");

    // Agent definitions: (id, binary_names, display_name)
    let agent_defs = [
        ("claude-code", vec!["claude-code"], "Claude Code"),
        ("codex", vec!["codex"], "Codex"),
        ("copilot", vec!["github-copilot-cli"], "Copilot"),
        ("gemini", vec!["gemini"], "Gemini"),
        ("amp", vec!["amp"], "Amp Code"),
        ("opencode", vec!["opencode"], "OpenCode"),
    ];

    let mut detected = Vec::new();

    for (id, binaries, display_name) in agent_defs {
        let available = binaries.iter().any(|bin| which::which(bin).is_ok());

        // Simplified auth check - for onboarding we just check if credentials exist
        let authenticated = if available {
            check_agent_authenticated(id).await
        } else {
            false
        };

        // Get version if available
        let version = if available {
            get_agent_version(binaries[0]).await
        } else {
            None
        };

        detected.push(DetectedAgent {
            id: id.to_string(),
            display_name: display_name.to_string(),
            version,
            available,
            authenticated,
        });
    }

    debug!(count = detected.len(), "Agent detection completed");
    detected
}

/// Check if an agent is authenticated.
///
/// This is a simplified check for onboarding purposes. Returns true if
/// credentials appear to exist for the agent.
async fn check_agent_authenticated(agent_id: &str) -> bool {
    match agent_id {
        "claude-code" => check_claude_auth().await,
        "codex" => check_codex_auth().await,
        "copilot" => check_copilot_auth().await,
        "gemini" => check_gemini_auth().await,
        "amp" => check_amp_auth().await,
        "opencode" => false, // OpenCode doesn't require auth
        _ => false,
    }
}

/// Get agent version if possible.
async fn get_agent_version(binary: &str) -> Option<String> {
    // Try common version flags
    for flag in ["--version", "-v", "version"] {
        if let Ok(output) = tokio::process::Command::new(binary).arg(flag).output().await {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                if let Some(version) = extract_version_from_output(&version_str) {
                    return Some(version);
                }
            }
        }
    }
    None
}

/// Extract version number from command output.
fn extract_version_from_output(output: &str) -> Option<String> {
    // Look for patterns like "1.2.3" or "v1.2.3"
    let version_regex = regex::Regex::new(r"v?(\d+\.\d+(?:\.\d+)?)").ok()?;
    version_regex
        .captures(output)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
}

// Agent-specific auth checks
// These are simplified versions - full credential validation is in ah-credentials

async fn check_claude_auth() -> bool {
    // Check for Claude config file
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".config").join("claude").join("config.json");
        config_path.exists()
    } else {
        false
    }
}

async fn check_codex_auth() -> bool {
    // Check for Codex auth file
    if let Some(home) = dirs::home_dir() {
        let auth_path = home.join(".codex").join("auth.json");
        auth_path.exists()
    } else {
        false
    }
}

async fn check_copilot_auth() -> bool {
    // Check for GitHub Copilot config
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".config").join("github-copilot").join("hosts.json");
        config_path.exists()
    } else {
        false
    }
}

async fn check_gemini_auth() -> bool {
    // Check for Gemini API key
    std::env::var("GEMINI_API_KEY").is_ok()
}

async fn check_amp_auth() -> bool {
    // Check for Amp credentials
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".amp").join("config.json");
        config_path.exists()
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_multiplexer_status_with_version() {
        let (avail, ver) = parse_multiplexer_status("available:3.4a");
        assert!(avail);
        assert_eq!(ver.as_deref(), Some("3.4a"));
    }

    #[test]
    fn test_parse_multiplexer_status_without_version() {
        let (avail, ver) = parse_multiplexer_status("available");
        assert!(avail);
        assert!(ver.is_none());
    }

    #[test]
    fn test_parse_multiplexer_status_not_available() {
        let (avail, _) = parse_multiplexer_status("not_available");
        assert!(!avail);
    }

    #[test]
    fn test_display_name_for_multiplexer() {
        assert_eq!(display_name_for_multiplexer("tmux"), "tmux");
        assert_eq!(display_name_for_multiplexer("zellij"), "Zellij");
        assert_eq!(display_name_for_multiplexer("screen"), "GNU Screen");
    }

    #[test]
    fn test_extract_version_from_output() {
        assert_eq!(
            extract_version_from_output("tmux 3.3a"),
            Some("3.3".to_string())
        );
        assert_eq!(
            extract_version_from_output("v1.2.3"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            extract_version_from_output("version 2.0.1"),
            Some("2.0.1".to_string())
        );
        assert_eq!(extract_version_from_output("no version here"), None);
    }
}
