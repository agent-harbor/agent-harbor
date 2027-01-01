// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared data types for the onboarding flow.

use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};

/// A terminal multiplexer detected on the local system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedMultiplexer {
    /// Canonical identifier used in configuration (e.g. "tmux", "zellij", "screen").
    pub id: String,
    /// Human-readable display name (e.g. "tmux", "Zellij", "GNU Screen").
    pub display_name: String,
    /// Version string when available.
    pub version: Option<String>,
    /// Whether the multiplexer binary is installed and functional.
    pub available: bool,
}

/// How an agent's authentication state was satisfied, which decides whether
/// onboarding may skip importing or signing in to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialSource {
    /// Credential was already imported and synced from the user's E2E vault.
    /// Onboarding pre-selects the agent and skips importing local credentials.
    VaultSynced,
    /// Credential is already present in the local Agent Harbor registry
    /// (`accounts.toml`). Onboarding pre-selects the agent and skips importing.
    LocalRegistry,
    /// Not in Agent Harbor's registry, but importable from a local system path
    /// (e.g. `~/.codex/auth.json`).
    SystemImportable,
    /// No credential found locally or in the vault; needs a provider sign-in.
    None,
}

/// An agent tool detected on the local system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedAgent {
    /// Canonical identifier stored in configuration (e.g. "claude-code", "codex").
    pub id: String,
    /// Human-readable display name (e.g. "Claude Code", "Codex").
    pub display_name: String,
    /// Version string when known. Detection leaves it out, because asking for
    /// it would start the agent.
    pub version: Option<String>,
    /// Whether the agent binary is installed (an executable on `PATH`).
    pub available: bool,
    /// Whether the agent is authenticated (has valid credentials).
    pub authenticated: bool,
    /// Whether the credential is already satisfied by Agent Harbor's own
    /// store (vault sync or local registry), so no import is needed.
    pub already_synced: bool,
    /// Provenance of the credential, used for smart-skipping.
    pub credential_source: CredentialSource,
}

/// A browser profile discovered on the local system with cookie status for AI services.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedBrowserProfile {
    /// Browser name (e.g. "Google Chrome", "Firefox").
    pub browser_name: String,
    /// Profile name within the browser (e.g. "Default", "Profile 1").
    pub profile_name: String,
    /// Path to the profile data directory.
    pub profile_path: std::path::PathBuf,
    /// Cookie status for each AI service checked.
    pub services: Vec<ServiceCookieStatus>,
}

impl DetectedBrowserProfile {
    /// Whether this profile offers anything to migrate: at least one AI
    /// service has session cookies that Agent Harbor's managed profile does
    /// not already hold. The migration step is skipped when this is false.
    pub fn has_unsynced_services(&self) -> bool {
        self.services.iter().any(|s| s.has_cookies && !s.already_synced)
    }
}

/// Cookie presence status for one AI service within a browser profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceCookieStatus {
    /// Service name (e.g. "ChatGPT", "Claude", "Gemini", "Grok").
    pub service: String,
    /// Whether active session cookies were found for this service.
    pub has_cookies: bool,
    /// Whether Agent Harbor's managed browser profile already holds session
    /// cookies for this service (from a vault sync), so it need not be migrated.
    pub already_synced: bool,
}

/// Result of migrating cookies from a single browser profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserMigrationResult {
    /// Source browser and profile display string.
    pub source: String,
    /// Number of cookies written.
    pub cookies_written: usize,
    /// Number of cookies skipped (already exist).
    pub cookies_skipped: usize,
    /// Warning messages from the migration.
    pub warnings: Vec<String>,
}

/// User selections made during the onboarding wizard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSelections {
    /// The chosen terminal multiplexer identifier (e.g. "tmux").
    pub multiplexer: String,
    /// The chosen agent identifiers (e.g. ["codex", "claude-code"]).
    pub agents: Vec<String>,
}

/// Metadata for a third-party agent supported by native session import.
///
/// IDs match `SessionFileAgent::as_str()` in `ah-cli` 1-to-1 so the onboarding
/// Advanced settings tree, REST API, config persistence, and import runner
/// share one canonical catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ThirdPartySessionImportAgent {
    pub id: &'static str,
    pub display_name: &'static str,
}

/// Canonical third-party agents supported for session import during onboarding.
pub const THIRD_PARTY_SESSION_IMPORT_AGENTS: &[ThirdPartySessionImportAgent] = &[
    ThirdPartySessionImportAgent {
        id: "claude-code",
        display_name: "Claude Code",
    },
    ThirdPartySessionImportAgent {
        id: "codex",
        display_name: "Codex",
    },
    ThirdPartySessionImportAgent {
        id: "cursor",
        display_name: "Cursor",
    },
    ThirdPartySessionImportAgent {
        id: "opencode",
        display_name: "OpenCode",
    },
    ThirdPartySessionImportAgent {
        id: "antigravity",
        display_name: "Antigravity",
    },
    ThirdPartySessionImportAgent {
        id: "gemini",
        display_name: "Gemini CLI",
    },
    ThirdPartySessionImportAgent {
        id: "copilot",
        display_name: "GitHub Copilot CLI",
    },
    ThirdPartySessionImportAgent {
        id: "copilot-chat",
        display_name: "VS Code Copilot Chat",
    },
    ThirdPartySessionImportAgent {
        id: "windsurf",
        display_name: "Windsurf",
    },
    ThirdPartySessionImportAgent {
        id: "zed",
        display_name: "Zed",
    },
    ThirdPartySessionImportAgent {
        id: "goose",
        display_name: "Goose",
    },
    ThirdPartySessionImportAgent {
        id: "grok",
        display_name: "Grok",
    },
    ThirdPartySessionImportAgent {
        id: "qwen",
        display_name: "Qwen Code",
    },
    ThirdPartySessionImportAgent {
        id: "muse",
        display_name: "Muse Code",
    },
    ThirdPartySessionImportAgent {
        id: "zcode",
        display_name: "ZCode",
    },
    ThirdPartySessionImportAgent {
        id: "minimax-code",
        display_name: "MiniMax Code",
    },
];

/// Whether `id` is a supported third-party session import agent identifier.
pub fn is_supported_session_import_agent(id: &str) -> bool {
    THIRD_PARTY_SESSION_IMPORT_AGENTS.iter().any(|agent| agent.id == id)
}

/// All canonical third-party session import agent identifiers (the `"Import all"` default).
pub fn default_session_import_agents() -> Vec<String> {
    THIRD_PARTY_SESSION_IMPORT_AGENTS
        .iter()
        .map(|agent| agent.id.to_string())
        .collect()
}

/// User preference for importing existing third-party agent sessions on
/// onboarding completion (Advanced settings).
///
/// Defaults to `"Import all"` (`enabled = true`, all supported third-party agents).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingSessionImportConfig {
    pub enabled: bool,
    pub agents: Vec<String>,
}

impl Default for OnboardingSessionImportConfig {
    fn default() -> Self {
        Self::import_all()
    }
}

impl OnboardingSessionImportConfig {
    /// Default state: import sessions from all supported third-party agents.
    pub fn import_all() -> Self {
        Self {
            enabled: true,
            agents: default_session_import_agents(),
        }
    }

    /// Disabled state: import no third-party sessions on completion.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            agents: Vec::new(),
        }
    }

    /// Validate and normalize an incoming onboarding session-import setting.
    ///
    /// - When `enabled` is `false`, returns [`Self::disabled`] regardless of `agents`.
    /// - When `enabled` is `true` and `agents` is `None`, returns [`Self::import_all`].
    /// - When `enabled` is `true` and `agents` is `Some(ids)`:
    ///   - Rejects unknown agent IDs.
    ///   - Deduplicates and preserves canonical catalog ordering.
    ///   - Empty list normalizes to [`Self::disabled`].
    pub fn resolve(enabled: bool, agents: Option<Vec<String>>) -> Result<Self, String> {
        if !enabled {
            return Ok(Self::disabled());
        }
        let Some(requested) = agents else {
            return Ok(Self::import_all());
        };
        let mut selected = std::collections::HashSet::with_capacity(requested.len());
        for raw in requested {
            let trimmed = raw.trim();
            if !is_supported_session_import_agent(trimmed) {
                return Err(format!(
                    "unsupported third-party session import agent '{trimmed}'"
                ));
            }
            selected.insert(trimmed.to_string());
        }
        if selected.is_empty() {
            return Ok(Self::disabled());
        }
        let ordered: Vec<String> = THIRD_PARTY_SESSION_IMPORT_AGENTS
            .iter()
            .filter(|agent| selected.contains(agent.id))
            .map(|agent| agent.id.to_string())
            .collect();
        Ok(Self {
            enabled: true,
            agents: ordered,
        })
    }
}

/// Outcome of triggering third-party session import when onboarding completes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionImportTriggerSummary {
    /// Whether a session import run was started for the selected agents.
    pub triggered: bool,
    /// True when the import is still continuing in the background after the
    /// completion response returned.
    #[serde(default)]
    pub in_progress: bool,
    /// Sessions newly imported/updated during the synchronous completion window.
    pub imported: u64,
    /// Sessions skipped (unchanged, excluded, or empty).
    pub skipped: u64,
    /// Sessions that failed to import.
    pub failed: u64,
    /// Canonical agent IDs included in the import.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Non-fatal error if the import could not be started or encountered an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Complete onboarding state including detected tools and current configuration.
///
/// This struct aggregates all information needed to render an onboarding wizard
/// (TUI or GUI) and provides methods for updating the configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingState {
    /// Detected terminal multiplexers.
    pub multiplexers: Vec<DetectedMultiplexer>,
    /// Detected coding agents.
    pub agents: Vec<DetectedAgent>,
    /// Whether the snapshot daemon is installed (macOS only).
    pub daemon_installed: bool,
    /// Whether the CLI symlink exists at /usr/local/bin/ah (macOS only).
    pub cli_symlink_exists: bool,
    /// Whether the FSKit extension is activated (macOS only).
    pub fskit_activated: bool,
    /// Currently configured selections (from existing config.toml).
    pub current_selections: Option<UserSelections>,
}

impl OnboardingState {
    /// Detect the current onboarding state by checking installed tools and
    /// reading existing configuration.
    ///
    /// This is the primary entry point for initializing the onboarding flow.
    pub async fn detect() -> anyhow::Result<Self> {
        let multiplexers = super::detect_multiplexers();
        let agents = super::detect_agents().await;

        let (default_mux, default_agents) = super::read_existing_selections();
        let current_selections = if default_mux.is_some() || !default_agents.is_empty() {
            Some(UserSelections {
                multiplexer: default_mux.unwrap_or_default(),
                agents: default_agents,
            })
        } else {
            None
        };

        let (daemon_installed, cli_symlink_exists, fskit_activated) = Self::detect_macos_status();

        Ok(Self {
            multiplexers,
            agents,
            daemon_installed,
            cli_symlink_exists,
            fskit_activated,
            current_selections,
        })
    }

    /// Persist user selections to the configuration file. A selection a pin
    /// covers is not written; it is reported in the result.
    pub fn persist_selections(
        &self,
        selections: &UserSelections,
    ) -> anyhow::Result<super::config::PersistedSelections> {
        Ok(super::persist_selections(selections)?)
    }

    /// Detect macOS-specific system state: daemon, CLI symlink, and FSKit extension.
    ///
    /// Returns `(daemon_installed, cli_symlink_exists, fskit_activated)`.
    /// On non-macOS platforms, all values are `false`.
    fn detect_macos_status() -> (bool, bool, bool) {
        if cfg!(not(target_os = "macos")) {
            return (false, false, false);
        }

        let daemon_installed =
            std::path::Path::new("/Library/LaunchDaemons/com.agentharbor.daemon.plist").exists();

        let cli_symlink_exists = std::path::Path::new("/usr/local/bin/ah").exists();

        let fskit_activated = std::process::Command::new("pluginkit")
            .args(["-m", "-p", "com.apple.fskit.fsmodule"])
            .reliable_output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .contains("com.agentharbor.AgentHarbor.AgentHarborFS")
            })
            .unwrap_or(false);

        (daemon_installed, cli_symlink_exists, fskit_activated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_import_defaults_to_import_all() {
        let config = OnboardingSessionImportConfig::default();
        assert!(config.enabled);
        assert_eq!(config.agents.len(), THIRD_PARTY_SESSION_IMPORT_AGENTS.len());
        assert!(config.agents.contains(&"claude-code".to_string()));
        assert!(config.agents.contains(&"codex".to_string()));
        assert!(config.agents.contains(&"cursor".to_string()));
        assert!(config.agents.contains(&"opencode".to_string()));
        assert!(config.agents.contains(&"antigravity".to_string()));
        assert!(config.agents.contains(&"gemini".to_string()));
    }

    #[test]
    fn session_import_resolve_handles_all_subset_disabled_and_unknown() {
        let all = OnboardingSessionImportConfig::resolve(true, None).expect("omitted -> all");
        assert_eq!(all, OnboardingSessionImportConfig::import_all());

        let subset = OnboardingSessionImportConfig::resolve(
            true,
            Some(vec!["codex".into(), "claude-code".into(), "codex".into()]),
        )
        .expect("valid subset");
        assert!(subset.enabled);
        assert_eq!(subset.agents, vec!["claude-code", "codex"]);

        let empty = OnboardingSessionImportConfig::resolve(true, Some(vec![])).expect("empty");
        assert!(!empty.enabled);
        assert!(empty.agents.is_empty());

        let disabled =
            OnboardingSessionImportConfig::resolve(false, Some(vec!["claude-code".into()]))
                .expect("disabled");
        assert!(!disabled.enabled);
        assert!(disabled.agents.is_empty());

        let err =
            OnboardingSessionImportConfig::resolve(true, Some(vec!["nonexistent-agent".into()]))
                .expect_err("unknown agent rejected");
        assert!(err.contains("nonexistent-agent"));
    }
}
