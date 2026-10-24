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
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::Duration;

/// Manages the lifecycle of a desktop session for an agent.
///
/// When dropped, cleanly shuts down sway and all associated processes.
/// Must be kept alive for the duration of the agent's execution.
#[cfg(target_os = "linux")]
pub struct DesktopSessionLifecycle {
    #[allow(dead_code)]
    substrate: Option<LinuxSubstrate>,
    supervisor: SessionSupervisor,
    supervisor_session_id: String,
    session_id: String,
    mcp_config_path: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl DesktopSessionLifecycle {
    /// Create a new desktop session. Starts sway compositor and D-Bus bus.
    pub fn new(session_name: Option<&str>) -> Result<Self> {
        Self::new_with_idle_timeout(
            session_name,
            Duration::from_secs(super::session::DEFAULT_IDLE_TIMEOUT_SECS),
        )
    }

    /// Create a new desktop session that is owned by a long-running agent.
    pub fn new_agent_owned(session_name: Option<&str>) -> Result<Self> {
        Self::new_with_idle_timeout(session_name, Duration::ZERO)
    }

    fn new_with_idle_timeout(session_name: Option<&str>, idle_timeout: Duration) -> Result<Self> {
        // An agent-owned session on the GuiAssert substrate is a serve
        // `--lifetime owner` session (specs/Computer-Use/GuiAssert-Substrate.md
        // § "Sessions"), which is not routed yet; never boot the native
        // desktop when GuiAssert was selected.
        if super::substrate::selected()? == super::substrate::DesktopSubstrate::Guiassert {
            anyhow::bail!(
                "agent-owned desktop sessions (`--with-desktop`) are not routed through the \
                 GuiAssert desktop substrate yet; unset AH_DESKTOP_SUBSTRATE, or start the \
                 session with `ah desktop session new` and pass it by name"
            );
        }
        let backend = super::session::DesktopSessionBackend::from_env();
        let substrate = if backend == super::session::DesktopSessionBackend::Mock {
            None
        } else {
            Some(LinuxSubstrate::bootstrap()?)
        };
        let supervisor = SessionSupervisor::new();

        let wayland_display = substrate
            .as_ref()
            .and_then(|substrate| substrate.wayland_display.clone())
            .unwrap_or_else(|| "mock-wayland".to_string());
        let dbus_addr = substrate
            .as_ref()
            .and_then(|substrate| substrate.dbus_session_bus_address.clone())
            .unwrap_or_else(|| "mock-dbus".to_string());

        let supervisor_session_id = supervisor.create_session(CreateSessionParams {
            host_id: gethostname::gethostname().to_string_lossy().to_string(),
            mode: ExecutionMode::IsolatedExecutorSession,
            owner: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
            display: wayland_display,
            a11y: dbus_addr,
            appium_ep: super::session::DEFAULT_APPIUM_ENDPOINT.to_string(),
            artifacts: format!(
                "/tmp/ah-desktop-artifacts/{}",
                session_name.unwrap_or("default")
            ),
        });

        let entity = super::session::register_current_process_session(
            session_name.map(ToOwned::to_owned),
            idle_timeout,
            super::session::DEFAULT_APPIUM_ENDPOINT.to_string(),
        )?;
        let session_id = entity.id.clone();

        tracing::info!(
            session_id = %session_id,
            supervisor_session_id = %supervisor_session_id,
            wayland = ?substrate.as_ref().and_then(|s| s.wayland_display.as_ref()),
            idle_timeout_seconds = entity.idle_timeout_seconds,
            "Desktop session created"
        );

        Ok(Self {
            substrate,
            supervisor,
            supervisor_session_id,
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
        if let Some(substrate) = self.substrate.as_ref() {
            substrate.apply_env_tokio(cmd);
        }
        cmd.env(
            ah_automation_sessions::EntityKind::Desktop.env_var(),
            &self.session_id,
        );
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
                    "env": self.env_map()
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
        pairs.push((
            ah_automation_sessions::EntityKind::Desktop.env_var().to_string(),
            self.session_id.clone(),
        ));
        if let Some(substrate) = self.substrate.as_ref() {
            if let Some(ref runtime_dir) = substrate.xdg_runtime_dir {
                pairs.push((
                    "XDG_RUNTIME_DIR".to_string(),
                    runtime_dir.to_string_lossy().into_owned(),
                ));
            }
            if let Some(ref display) = substrate.wayland_display {
                pairs.push(("WAYLAND_DISPLAY".to_string(), display.clone()));
                pairs.push(("XDG_SESSION_TYPE".to_string(), "wayland".to_string()));
            }
            if let Some(ref addr) = substrate.dbus_session_bus_address {
                pairs.push(("DBUS_SESSION_BUS_ADDRESS".to_string(), addr.clone()));
            }
        }
        pairs
    }

    fn env_map(&self) -> std::collections::HashMap<String, String> {
        self.env_pairs().into_iter().collect()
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
        super::session::unregister_session(&self.session_id);
        self.supervisor.stop_session(&self.supervisor_session_id);
        self.cleanup_mcp_config();
        // LinuxSubstrate::drop() handles killing sway and dbus
    }
}
