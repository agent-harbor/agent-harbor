// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop session lifecycle manager for agent integration.
//!
//! Wraps [`LinuxSubstrate`] and [`SessionSupervisor`] to provide a single
//! RAII handle that boots a headless sway compositor, creates a desktop
//! session, and tears everything down when dropped.
//!
//! The lifecycle must be kept alive for the duration of the agent's
//! execution. When it goes out of scope, `Drop` shuts down sway,
//! cleans up the MCP config file, and stops the session.

#[cfg(target_os = "linux")]
use super::linux_substrate::LinuxSubstrate;
#[cfg(target_os = "linux")]
use super::session_supervisor::{CreateSessionParams, SessionSupervisor};
#[cfg(target_os = "linux")]
use ah_domain_types::desktop_session::ExecutionMode;
#[cfg(target_os = "linux")]
use anyhow::Result;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

/// Manages the lifecycle of a desktop session for an agent.
///
/// When dropped, cleanly shuts down sway and all associated processes.
/// Must be kept alive for the duration of the agent's execution.
#[cfg(target_os = "linux")]
pub struct DesktopSessionLifecycle {
    #[allow(dead_code)]
    substrate: LinuxSubstrate,
    supervisor: SessionSupervisor,
    session_id: String,
    mcp_config_path: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl DesktopSessionLifecycle {
    /// Create a new desktop session. Starts sway compositor and D-Bus bus.
    pub fn new(session_name: Option<&str>) -> Result<Self> {
        let substrate = LinuxSubstrate::bootstrap()?;
        let supervisor = SessionSupervisor::new();

        let wayland_display =
            substrate.wayland_display.clone().unwrap_or_else(|| "unknown".to_string());
        let dbus_addr = substrate
            .dbus_session_bus_address
            .clone()
            .unwrap_or_else(|| "unknown".to_string());

        let session_id = supervisor.create_session(CreateSessionParams {
            host_id: gethostname::gethostname().to_string_lossy().to_string(),
            mode: ExecutionMode::IsolatedExecutorSession,
            owner: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
            display: wayland_display,
            a11y: dbus_addr,
            appium_ep: "http://127.0.0.1:4723".to_string(),
            artifacts: format!(
                "/tmp/ah-desktop-artifacts/{}",
                session_name.unwrap_or("default")
            ),
        });

        tracing::info!(
            session_id = %session_id,
            wayland = ?substrate.wayland_display,
            "Desktop session created"
        );

        Ok(Self {
            substrate,
            supervisor,
            session_id,
            mcp_config_path: None,
        })
    }

    /// Get the session ID.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Apply environment variables to a tokio Command.
    pub fn apply_env_tokio(&self, cmd: &mut tokio::process::Command) {
        self.substrate.apply_env_tokio(cmd);
    }

    /// Generate an MCP config JSON file for the desktop automation server.
    /// Returns the path to the temp config file.
    pub fn generate_mcp_config(&mut self) -> Result<PathBuf> {
        let config_dir = std::env::temp_dir().join("ah-desktop-mcp");
        std::fs::create_dir_all(&config_dir)?;

        let config_path = config_dir.join(format!("{}.json", self.session_id));

        // The MCP server is the `ah` binary itself with `desktop` subcommand
        let ah_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ah"));

        let config = serde_json::json!({
            "mcpServers": {
                "desktop-automation": {
                    "command": ah_path.to_string_lossy(),
                    "args": ["desktop", "mcp-server", "--session", &self.session_id],
                    "env": self.substrate.env_vars()
                }
            }
        });

        std::fs::write(&config_path, serde_json::to_string_pretty(&config)?)?;
        self.mcp_config_path = Some(config_path.clone());

        tracing::info!(path = %config_path.display(), "Generated desktop MCP config");
        Ok(config_path)
    }

    /// Get the substrate's environment variables as key-value pairs
    /// suitable for adding to an AgentLaunchConfig.
    pub fn env_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(ref display) = self.substrate.wayland_display {
            pairs.push(("WAYLAND_DISPLAY".to_string(), display.clone()));
            pairs.push(("XDG_SESSION_TYPE".to_string(), "wayland".to_string()));
        }
        if let Some(ref addr) = self.substrate.dbus_session_bus_address {
            pairs.push(("DBUS_SESSION_BUS_ADDRESS".to_string(), addr.clone()));
        }
        pairs
    }

    /// Install the desktop automation skill file into the agent's home directory.
    ///
    /// Writes the skill to both `.claude/skills/` and `.codex/skills/` so it
    /// is discoverable by Claude Code and Codex at startup.  Other agents
    /// rely solely on MCP tool descriptions.
    pub fn install_skill(&self, agent_home: &Path) -> Result<()> {
        let skill_content = include_str!("skill/SKILL.md");

        // Claude Code: ~/.claude/skills/desktop-automation/SKILL.md
        let claude_dir = agent_home.join(".claude/skills/desktop-automation");
        std::fs::create_dir_all(&claude_dir)?;
        std::fs::write(claude_dir.join("SKILL.md"), skill_content)?;
        tracing::info!(path = %claude_dir.display(), "Installed desktop skill (Claude)");

        // Codex: ~/.codex/skills/desktop-automation/SKILL.md
        let codex_dir = agent_home.join(".codex/skills/desktop-automation");
        std::fs::create_dir_all(&codex_dir)?;
        std::fs::write(codex_dir.join("SKILL.md"), skill_content)?;
        tracing::info!(path = %codex_dir.display(), "Installed desktop skill (Codex)");

        Ok(())
    }

    /// Clean up the MCP config file.
    fn cleanup_mcp_config(&self) {
        if let Some(ref path) = self.mcp_config_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for DesktopSessionLifecycle {
    fn drop(&mut self) {
        tracing::info!(session_id = %self.session_id, "Shutting down desktop session");
        self.supervisor.stop_session(&self.session_id);
        self.cleanup_mcp_config();
        // LinuxSubstrate::drop() handles killing sway and dbus
    }
}
