// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for onboarding.
//!
//! Detects installed terminal multiplexers and coding agents to populate
//! the onboarding wizard choices. Reuses multiplexer detection from ah-mux
//! and implements agent detection based on binary availability and credential
//! presence.

use super::types::{
    BrowserMigrationResult, DetectedAgent, DetectedBrowserProfile, DetectedMultiplexer,
    ServiceCookieStatus,
};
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

fn binary_version_status(binary: &str, version_args: &[&str]) -> String {
    if which::which(binary).is_err() {
        return "not_available".to_string();
    }
    match bounded_version_output(binary, version_args) {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let trimmed = stdout.trim();
            if trimmed.is_empty() {
                "available".to_string()
            } else {
                format!("available:{}", trimmed)
            }
        }
        _ => "available".to_string(),
    }
}

fn get_tmux_status() -> String {
    binary_version_status("tmux", &["-V"])
}

fn get_zellij_status() -> String {
    binary_version_status("zellij", &["--version"])
}

fn get_screen_status() -> String {
    binary_version_status("screen", &["--version"])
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

/// How long each version probe in this module may take. A native binary
/// answers in milliseconds and a Node-based CLI in a second or two on a cold
/// cache; past this the probe is killed, with its process group.
const VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `binary args…` bounded by [`VERSION_PROBE_TIMEOUT`]
/// ([`ah_proc_contain::bounded_output::output_within`]). A probe that does not
/// answer is killed and logged with the binary's name.
fn bounded_version_output(
    binary: &str,
    args: &[&str],
) -> Result<std::process::Output, ah_proc_contain::bounded_output::BoundedOutputError> {
    use ah_proc_contain::bounded_output::{BoundedOutputError, output_within};

    let mut command = std::process::Command::new(binary);
    command.args(args);
    let result = output_within(command, VERSION_PROBE_TIMEOUT);
    if let Err(BoundedOutputError::TimedOut(limit)) = &result {
        tracing::warn!(
            binary,
            ?args,
            timeout_secs = limit.as_secs_f64(),
            "`{binary} {}` did not answer within {}s and was killed; its version is unknown",
            args.join(" "),
            limit.as_secs_f64()
        );
    }
    result
}

/// Get agent version if possible.
async fn get_agent_version(binary: &str) -> Option<String> {
    // Try common version flags
    for flag in ["--version", "-v", "version"] {
        let probe_binary = binary.to_string();
        let output =
            tokio::task::spawn_blocking(move || bounded_version_output(&probe_binary, &[flag]))
                .await;
        // A binary that hung on one flag is not asked again with the next.
        if let Ok(Err(ah_proc_contain::bounded_output::BoundedOutputError::TimedOut(_))) = output {
            return None;
        }
        if let Ok(Ok(output)) = output {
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

// ---------------------------------------------------------------------------
// Browser profile detection
// ---------------------------------------------------------------------------

/// AI service domain groups used to probe browser profiles for active sessions.
const AI_SERVICE_DOMAINS: &[(&str, &[&str])] = &[
    ("ChatGPT", &[".chatgpt.com", ".openai.com"]),
    ("Claude", &[".claude.ai"]),
    ("Gemini", &[".google.com"]),
    ("Grok", &[".x.com", ".twitter.com", ".grok.com"]),
];

/// Discover installed browsers and check each profile for AI service cookies.
///
/// Returns a list of browser profiles that have at least one active AI service
/// session, suitable for offering cookie migration during onboarding.
pub fn detect_browser_profiles() -> Vec<DetectedBrowserProfile> {
    use browser_credentials_migration::{
        CookieReader, chromium::ChromiumCookieStore, firefox::FirefoxCookieStore,
    };

    debug!("Detecting browser profiles with AI service cookies for onboarding");

    let installations = browser_credentials_migration::discover_browsers();
    let mut profiles = Vec::new();

    for install in &installations {
        for profile_info in &install.profiles {
            let family = &install.family;

            // Check each AI service by trying to read cookies from this profile
            let services: Vec<ServiceCookieStatus> = AI_SERVICE_DOMAINS
                .iter()
                .map(|(service_name, domains)| {
                    let has_cookies = match *family {
                        browser_credentials_migration::BrowserFamily::Chromium => {
                            let store = ChromiumCookieStore::new(&profile_info.path);
                            store.read_cookies(domains).map(|c| !c.is_empty()).unwrap_or(false)
                        }
                        browser_credentials_migration::BrowserFamily::Firefox => {
                            let store = FirefoxCookieStore::new(&profile_info.path);
                            store.read_cookies(domains).map(|c| !c.is_empty()).unwrap_or(false)
                        }
                        browser_credentials_migration::BrowserFamily::Safari => false,
                    };
                    ServiceCookieStatus {
                        service: service_name.to_string(),
                        has_cookies,
                    }
                })
                .collect();

            // Only include profiles that have at least one active service
            if services.iter().any(|s| s.has_cookies) {
                profiles.push(DetectedBrowserProfile {
                    browser_name: install.name.clone(),
                    profile_name: profile_info.name.clone(),
                    profile_path: profile_info.path.clone(),
                    services,
                });
            }
        }
    }

    debug!(
        count = profiles.len(),
        "Browser profile detection completed"
    );
    profiles
}

/// Migrate cookies from a browser profile to the agent browser profile.
///
/// Reads cookies for AI service domains from the source profile and writes
/// them to the agent's Chromium profile at the default profile location.
pub fn migrate_browser_cookies(
    source_profile_path: &std::path::Path,
) -> anyhow::Result<BrowserMigrationResult> {
    use browser_credentials_migration::{
        BrowserFamily, chromium::ChromiumCookieStore, firefox::FirefoxCookieStore, migrate_cookies,
    };

    debug!(
        ?source_profile_path,
        "Migrating browser cookies for onboarding"
    );

    // Determine source browser family from the profile path structure
    let source_family = detect_browser_family(source_profile_path);

    // Resolve the agent browser profile target directory
    let agent_profile_dir = agent_browser_profiles::resolve_profile_dir(None)?;
    let target_cookie_dir = agent_profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&target_cookie_dir)?;

    // Domains to migrate (covers all AI services)
    let domains: &[&str] = &[
        ".chatgpt.com",
        ".openai.com",
        ".claude.ai",
        ".google.com",
        ".x.com",
        ".twitter.com",
        ".grok.com",
    ];

    let target = ChromiumCookieStore::new(&target_cookie_dir);

    let report = match source_family {
        BrowserFamily::Chromium => {
            let reader = ChromiumCookieStore::new(source_profile_path);
            migrate_cookies(&reader, &target, domains)?
        }
        BrowserFamily::Firefox => {
            let reader = FirefoxCookieStore::new(source_profile_path);
            migrate_cookies(&reader, &target, domains)?
        }
        BrowserFamily::Safari => {
            anyhow::bail!("Safari cookie migration is not yet supported");
        }
    };

    let source_display = source_profile_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    Ok(BrowserMigrationResult {
        source: source_display,
        cookies_written: report.cookies_written,
        cookies_skipped: report.cookies_skipped,
        warnings: report.warnings,
    })
}

/// Detect browser family from a profile path by looking for characteristic files.
fn detect_browser_family(
    profile_path: &std::path::Path,
) -> browser_credentials_migration::BrowserFamily {
    // Firefox profiles contain places.sqlite; Chromium profiles contain History
    if profile_path.join("places.sqlite").exists() {
        browser_credentials_migration::BrowserFamily::Firefox
    } else if profile_path.join("History").exists() || profile_path.join("Cookies").exists() {
        browser_credentials_migration::BrowserFamily::Chromium
    } else {
        // Default to Chromium — the writer is always Chromium anyway
        browser_credentials_migration::BrowserFamily::Chromium
    }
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
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_with_version() {
        let (avail, ver) = parse_multiplexer_status("available:3.4a");
        assert!(avail);
        assert_eq!(ver.as_deref(), Some("3.4a"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_without_version() {
        let (avail, ver) = parse_multiplexer_status("available");
        assert!(avail);
        assert!(ver.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_not_available() {
        let (avail, _) = parse_multiplexer_status("not_available");
        assert!(!avail);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_display_name_for_multiplexer() {
        assert_eq!(display_name_for_multiplexer("tmux"), "tmux");
        assert_eq!(display_name_for_multiplexer("zellij"), "Zellij");
        assert_eq!(display_name_for_multiplexer("screen"), "GNU Screen");
    }

    #[test]
    #[serial_test::parallel(env)]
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
