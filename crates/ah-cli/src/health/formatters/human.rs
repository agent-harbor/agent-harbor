// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human-readable formatter for console output

use super::HealthFormatter;
use super::guidance::{get_kitty_configuration_guidance, get_zellij_version_guidance};
use crate::health::types::{
    AgentHealthStatus, BrowserProfilesHealth, FsSnapshotHealthStatus, ShellInfo,
    TerminalEnvironmentInfo,
};
use std::collections::HashMap;

/// Human-readable formatter for console output
#[allow(dead_code)]
pub(crate) struct HumanReadableFormatter;

impl HumanReadableFormatter {
    /// Format the complete health check report with header
    #[allow(clippy::too_many_arguments, dead_code)]
    pub fn format_full_report(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
        agents: &[AgentHealthStatus],
        browser_profiles: Option<&BrowserProfilesHealth>,
        fs_snapshot: Option<&FsSnapshotHealthStatus>,
        with_credentials: bool,
    ) -> String {
        let mut output = String::new();
        output.push_str("🔍 Agent Harbor Health Check\n");
        output.push_str("==============================\n");
        output.push('\n');

        output.push_str(&self.format_terminal_info(shell, environments, multiplexers));
        output.push_str(&self.format_agents_summary(agents, with_credentials));

        // Add browser profiles status if available
        if let Some(bp_health) = browser_profiles {
            output.push_str(&self.format_browser_profiles(bp_health));
        }

        // Add FS snapshot status if available
        if let Some(fs_status) = fs_snapshot {
            output.push_str(&self.format_fs_snapshot_status(fs_status));
        }

        output
    }
}

impl HealthFormatter for HumanReadableFormatter {
    fn format_agent_status(&self, status: &AgentHealthStatus, with_credentials: bool) -> String {
        let mut output = String::new();
        output.push_str(&format!("{}:\n", status.name));

        // Availability and version
        if status.available {
            if let Some(version) = &status.version {
                output.push_str(&format!("  ✅ Available (v{})\n", version));
            } else {
                output.push_str("  ✅ Available\n");
            }
        } else {
            if let Some(error) = &status.error {
                output.push_str(&format!("  ❌ {}\n", error));
            } else {
                output.push_str("  ❌ Not available\n");
            }
            return output;
        }

        // Authentication status
        if status.authenticated {
            if let Some(auth_method) = &status.auth_method {
                output.push_str(&format!("  ✅ Authenticated via {}\n", auth_method));
            } else {
                output.push_str("  ✅ Authenticated\n");
            }

            if let Some(auth_source) = &status.auth_source {
                if with_credentials {
                    output.push_str(&format!("  ✅ Authentication source: {}\n", auth_source));
                } else {
                    output.push_str("  ✅ Authentication source found (use --with-credentials to display details)\n");
                }
            }
        } else {
            output.push_str("  ⚠️  Not authenticated");
            if let Some(error) = &status.error {
                output.push_str(&format!(" - {}", error));
            }
            output.push('\n');
        }

        // Notes and warnings
        for note in &status.notes {
            output.push_str(&format!("  💡 {}\n", note));
        }

        // Timeout indicator
        if status.timed_out {
            output.push_str("  ❌ Status check timed out\n");
        }

        output
    }

    fn format_agents_summary(
        &self,
        agents: &[AgentHealthStatus],
        with_credentials: bool,
    ) -> String {
        let mut output = String::new();
        output.push_str(&format!("\n{:-<40}\n", ""));
        output.push_str("🤖 Agent Health\n");
        output.push_str(&format!("{:-<40}\n", ""));

        for agent in agents {
            output.push_str(&self.format_agent_status(agent, with_credentials));
            output.push('\n');
        }

        output
    }

    fn format_terminal_info(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
    ) -> String {
        let mut output = String::new();

        // Shell detection
        output.push_str(&format!("{:-<40}\n", ""));
        output.push_str("🐚 Shell\n");
        output.push_str(&format!("{:-<40}\n", ""));

        if let Some(shell_info) = shell {
            output.push_str(&format!("✅ Current shell: {}\n", shell_info.display()));
            output.push_str(&format!("  Detected via: {}\n", shell_info.detected_via));
        } else {
            output.push_str("❓ Could not determine current shell\n");
        }
        output.push('\n');

        // Terminal environments
        output.push_str(&format!("{:-<40}\n", ""));
        output.push_str("📺 Terminal Environment\n");
        output.push_str(&format!("{:-<40}\n", ""));

        if environments.is_empty() {
            output.push_str("❌ No terminal environment detected\n");
        } else {
            output.push_str("✅ Detected environments (outermost to innermost):\n");
            for (i, env) in environments.iter().enumerate() {
                let indent = "  ".repeat(i);
                output.push_str(&format!("{}{}\n", indent, env.display()));
            }

            // Check for Kitty-specific configuration guidance
            if environments.iter().any(|env| env.name.contains("Kitty")) {
                output.push('\n');
                output.push_str(&get_kitty_configuration_guidance());
            }

            // Check for Zellij-specific version guidance
            if let Some(zellij_env) = environments.iter().find(|env| env.name.contains("Zellij")) {
                output.push('\n');
                output.push_str(&get_zellij_version_guidance(zellij_env.version.as_deref()));
            }
        }
        output.push('\n');

        // Multiplexer availability
        output.push_str(&format!("{:-<40}\n", ""));
        output.push_str("🔧 Terminal Multiplexer Availability\n");
        output.push_str(&format!("{:-<40}\n", ""));

        let mut zellij_version_for_guidance: Option<String> = None;

        for (name, status) in multiplexers {
            // Parse status string - it can be "available:version" or just "available"
            let (base_status, version) = if let Some(colon_pos) = status.find(':') {
                (&status[..colon_pos], Some(&status[colon_pos + 1..]))
            } else {
                (status.as_str(), None)
            };

            // Capture zellij version for guidance if not already shown in environments
            if name == "zellij"
                && version.is_some()
                && !environments.iter().any(|env| env.name.contains("Zellij"))
            {
                zellij_version_for_guidance = version.map(|v| v.to_string());
            }

            let (emoji, desc) = match base_status {
                "available" => {
                    if let Some(ver) = version {
                        ("✅", format!("Available (v{})", ver))
                    } else {
                        ("✅", "Available".to_string())
                    }
                }
                "not_available" => ("❌", "Not available".to_string()),
                "failed_to_initialize" => ("❌", "Failed to initialize".to_string()),
                _ => ("❓", "Unknown status".to_string()),
            };
            output.push_str(&format!("{} {}: {}\n", emoji, name, desc));
        }

        // Show Zellij version guidance if available but not running in Zellij environment
        if let Some(version) = zellij_version_for_guidance {
            output.push('\n');
            output.push_str(&get_zellij_version_guidance(Some(&version)));
        }

        output.push('\n');
        output
    }

    fn format_fs_snapshot_status(&self, status: &FsSnapshotHealthStatus) -> String {
        let mut output = String::new();

        output.push_str(&format!("{:-<40}\n", ""));
        output.push_str("📁 Filesystem Snapshot Provider\n");
        output.push_str(&format!("{:-<40}\n", ""));

        // Path being analyzed
        output.push_str(&format!("Path: {}\n", status.path));

        // Check for errors first
        if let Some(error) = &status.error {
            output.push_str(&format!("❌ Detection failed: {}\n", error));
            push_other_providers(status, &mut output);
            output.push('\n');
            return output;
        }

        // Provider status
        let status_emoji = if status.healthy && status.score > 0 {
            "✅"
        } else if status.healthy {
            "⚠️"
        } else {
            "❌"
        };
        output.push_str(&format!(
            "{} Provider: {} (score: {})\n",
            status_emoji, status.provider, status.score
        ));

        // Filesystem type and mount point
        if let Some(fs_type) = &status.filesystem_type {
            output.push_str(&format!("  Filesystem type: {}\n", fs_type));
        }
        if let Some(mount_point) = &status.mount_point {
            output.push_str(&format!("  Mount point: {}\n", mount_point));
        }

        // CoW overlay support
        let cow_emoji = if status.supports_cow_overlay {
            "✅"
        } else {
            "❌"
        };
        output.push_str(&format!(
            "  {} CoW overlay support: {}\n",
            cow_emoji,
            if status.supports_cow_overlay {
                "yes"
            } else {
                "no"
            }
        ));

        // Detection notes
        if !status.detection_notes.is_empty() {
            output.push_str("  Notes:\n");
            for note in &status.detection_notes {
                output.push_str(&format!("    - {}\n", note));
            }
        }

        // Provider-specific details (e.g., git version, shadow repo status)
        if !status.provider_data.is_empty() {
            output.push_str("  Provider details:\n");
            // Sort keys for deterministic output
            let mut keys: Vec<&String> = status.provider_data.keys().collect();
            keys.sort();
            for key in keys {
                if let Some(value) = status.provider_data.get(key) {
                    // Convert snake_case keys to human-readable labels
                    let label = key.replace('_', " ");
                    output.push_str(&format!("    {}: {}\n", label, value));
                }
            }
        }

        push_other_providers(status, &mut output);
        output.push('\n');
        output
    }

    fn format_browser_profiles(&self, health: &BrowserProfilesHealth) -> String {
        let mut output = String::new();

        output.push_str(&format!("{:-<40}\n", ""));
        output.push_str("🌐 Browser Profiles\n");
        output.push_str(&format!("{:-<40}\n", ""));

        if let Some(error) = &health.error {
            output.push_str(&format!("❌ {}\n", error));
            output.push('\n');
            return output;
        }

        output.push_str(&format!("Base directory: {}\n", health.base_dir.display()));

        if health.profiles.is_empty() {
            output.push_str("❌ No browser profiles found\n");
            output.push_str("  💡 Create one with: ah browser-profiles create default\n");
            output.push('\n');
            return output;
        }

        for profile in &health.profiles {
            output.push_str(&format!("\nProfile: {}\n", profile.name));

            if let Some(error) = &profile.error {
                output.push_str(&format!("  ❌ Error: {}\n", error));
                continue;
            }

            if profile.services.is_empty() {
                output.push_str("  (no login expectations configured)\n");
                continue;
            }

            for svc in &profile.services {
                use crate::health::cookie_check::CookieVerification;

                match &svc.cookie_status {
                    CookieVerification::Verified => {
                        if let Some(username) = &svc.username {
                            output.push_str(&format!("  ✅ {} ({})\n", svc.service, username));
                        } else {
                            output.push_str(&format!("  ✅ {}\n", svc.service));
                        }
                    }
                    CookieVerification::NoSessionCookies => {
                        output.push_str(&format!(
                            "  ⚠️  {} — no session cookies, login needed\n",
                            svc.service
                        ));
                    }
                    CookieVerification::NoCookieDb => {
                        output.push_str(&format!("  ⚠️  {} — profile not yet used\n", svc.service));
                    }
                    CookieVerification::CookieDbError(msg) => {
                        output.push_str(&format!("  ⚠️  {} — {}\n", svc.service, msg));
                    }
                }
            }
        }

        output.push('\n');
        output
    }
}

/// Append the providers that were probed but not selected, with the notes that
/// explain why (e.g. ZFS found but its snapshots daemon unreachable).
fn push_other_providers(status: &FsSnapshotHealthStatus, output: &mut String) {
    if status.other_providers.is_empty() {
        return;
    }
    output.push_str("  Also probed:\n");
    for other in &status.other_providers {
        output.push_str(&format!(
            "    {} (score: {}, CoW overlay: {})\n",
            other.provider,
            other.score,
            if other.supports_cow_overlay {
                "yes"
            } else {
                "no"
            }
        ));
        for note in &other.notes {
            output.push_str(&format!("      - {}\n", note));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::types::FsSnapshotHealthStatus;

    /// Verifies that the human formatter renders provider_data as "Provider details:".
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_fs_snapshot_with_provider_data() {
        let mut provider_data = HashMap::new();
        provider_data.insert("git_version".to_string(), "git version 2.43.0".to_string());
        provider_data.insert("shadow_repo_exists".to_string(), "false".to_string());

        let status = FsSnapshotHealthStatus::new("/test/path".to_string(), "Git".to_string())
            .with_capabilities(10, false)
            .with_provider_data(provider_data);

        let formatter = HumanReadableFormatter;
        let output = formatter.format_fs_snapshot_status(&status);

        assert!(
            output.contains("Provider details:"),
            "output should contain 'Provider details:' section"
        );
        assert!(
            output.contains("git version: git version 2.43.0"),
            "output should contain git version entry"
        );
        assert!(
            output.contains("shadow repo exists: false"),
            "output should contain shadow repo exists entry"
        );
    }

    /// A losing provider's notes are the explanation for a surprising choice
    /// and must be printed — on success and, above all, when nothing is usable.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_fs_snapshot_lists_other_probed_providers() {
        let zfs = crate::health::types::ProbedProviderSummary {
            provider: "Zfs".to_string(),
            score: 0,
            supports_cow_overlay: false,
            notes: vec!["ZFS snapshots daemon is not available".to_string()],
        };
        let formatter = HumanReadableFormatter;

        let selected = FsSnapshotHealthStatus::new("/test/path".to_string(), "Git".to_string())
            .with_capabilities(10, false)
            .with_other_providers(vec![zfs.clone()]);
        let output = formatter.format_fs_snapshot_status(&selected);
        assert!(output.contains("Also probed:"), "{output}");
        assert!(
            output.contains("Zfs (score: 0, CoW overlay: no)"),
            "{output}"
        );
        assert!(
            output.contains("- ZFS snapshots daemon is not available"),
            "{output}"
        );

        let failed = FsSnapshotHealthStatus::with_error(
            "/test/path".to_string(),
            "No suitable provider found".to_string(),
        )
        .with_other_providers(vec![zfs]);
        let output = formatter.format_fs_snapshot_status(&failed);
        assert!(output.contains("Detection failed"), "{output}");
        assert!(
            output.contains("- ZFS snapshots daemon is not available"),
            "{output}"
        );
    }

    /// Verifies that the human formatter omits "Provider details:" when provider_data is empty.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_fs_snapshot_without_provider_data() {
        let status = FsSnapshotHealthStatus::new("/test/path".to_string(), "Git".to_string())
            .with_capabilities(10, false);

        let formatter = HumanReadableFormatter;
        let output = formatter.format_fs_snapshot_status(&status);

        assert!(
            !output.contains("Provider details:"),
            "output should not contain 'Provider details:' when provider_data is empty"
        );
    }

    /// Verifies that provider_data keys are sorted alphabetically in the output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_fs_snapshot_provider_data_sorted() {
        let mut provider_data = HashMap::new();
        provider_data.insert("worktree_support".to_string(), "true".to_string());
        provider_data.insert("git_version".to_string(), "git version 2.43.0".to_string());
        provider_data.insert("repository_state".to_string(), "clean".to_string());

        let status = FsSnapshotHealthStatus::new("/test/path".to_string(), "Git".to_string())
            .with_capabilities(10, false)
            .with_provider_data(provider_data);

        let formatter = HumanReadableFormatter;
        let output = formatter.format_fs_snapshot_status(&status);

        // Verify ordering: git_version < repository_state < worktree_support
        let git_pos = output.find("git version:").expect("should contain git version");
        let repo_pos = output.find("repository state:").expect("should contain repository state");
        let wt_pos = output.find("worktree support:").expect("should contain worktree support");
        assert!(
            git_pos < repo_pos && repo_pos < wt_pos,
            "keys should be sorted alphabetically"
        );
    }
}
