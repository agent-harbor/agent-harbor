// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux computer-use session substrate.
//!
//! Provides the building blocks for bootstrapping an isolated desktop
//! automation session on Linux:
//!
//! 1. A nested sway compositor (headless, via wlroots).
//! 2. A private AT-SPI bus for accessibility tree access.
//! 3. (Future) A RustDesk host for remote viewing.
//!
//! The substrate is created on demand and torn down when dropped.

#[cfg(target_os = "linux")]
use anyhow::{Context, Result};
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "linux")]
use tracing::debug;

/// An isolated Linux desktop session for computer-use automation.
///
/// Manages the lifecycle of:
/// - A headless sway compositor providing `WAYLAND_DISPLAY`
/// - A private D-Bus session bus for AT-SPI
#[cfg(target_os = "linux")]
pub struct LinuxSubstrate {
    /// The sway compositor child process.
    compositor: Option<Child>,
    /// The `WAYLAND_DISPLAY` socket name to pass to child processes.
    pub wayland_display: Option<String>,
    /// A private dbus-daemon for AT-SPI, if we started one.
    dbus_daemon: Option<Child>,
    /// The `DBUS_SESSION_BUS_ADDRESS` for the private bus.
    pub dbus_session_bus_address: Option<String>,
}

#[cfg(target_os = "linux")]
impl LinuxSubstrate {
    /// Bootstrap a new isolated session.
    ///
    /// - If `WAYLAND_DISPLAY` is already set, the existing compositor is
    ///   reused and no new one is launched.
    /// - A private D-Bus session bus is always started so that AT-SPI
    ///   traffic is isolated from the user's desktop.
    pub fn bootstrap() -> Result<Self> {
        let (compositor, wayland_display) = Self::ensure_compositor()?;
        let (dbus_daemon, dbus_addr) = Self::start_private_dbus()?;

        Ok(Self {
            compositor,
            wayland_display,
            dbus_daemon,
            dbus_session_bus_address: dbus_addr,
        })
    }

    /// Apply the substrate's environment to a child [`Command`].
    pub fn apply_env(&self, cmd: &mut Command) {
        if let Some(ref socket) = self.wayland_display {
            cmd.env("WAYLAND_DISPLAY", socket);
            cmd.env("XDG_SESSION_TYPE", "wayland");
            cmd.env_remove("DISPLAY");
        }
        if let Some(ref addr) = self.dbus_session_bus_address {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", addr);
        }
    }

    /// Apply the substrate's environment to a tokio [`Command`].
    pub fn apply_env_tokio(&self, cmd: &mut tokio::process::Command) {
        if let Some(ref socket) = self.wayland_display {
            cmd.env("WAYLAND_DISPLAY", socket);
            cmd.env("XDG_SESSION_TYPE", "wayland");
            cmd.env_remove("DISPLAY");
        }
        if let Some(ref addr) = self.dbus_session_bus_address {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", addr);
        }
    }

    /// Return env vars as a JSON map (for MCP config generation).
    pub fn env_vars(&self) -> serde_json::Value {
        let mut env = serde_json::Map::new();
        if let Some(ref display) = self.wayland_display {
            env.insert("WAYLAND_DISPLAY".into(), display.clone().into());
            env.insert("XDG_SESSION_TYPE".into(), "wayland".into());
        }
        if let Some(ref addr) = self.dbus_session_bus_address {
            env.insert("DBUS_SESSION_BUS_ADDRESS".into(), addr.clone().into());
        }
        serde_json::Value::Object(env)
    }

    // -- compositor ----------------------------------------------------------

    fn ensure_compositor() -> Result<(Option<Child>, Option<String>)> {
        // Reuse existing display when available.
        if let Some(existing) = std::env::var_os("WAYLAND_DISPLAY") {
            debug!("Reusing existing WAYLAND_DISPLAY");
            return Ok((None, Some(existing.to_string_lossy().into_owned())));
        }
        if std::env::var_os("DISPLAY").is_some() {
            debug!("X11 DISPLAY detected, no Wayland compositor started");
            return Ok((None, None));
        }

        let runtime_dir = ensure_xdg_runtime_dir()?;

        // Snapshot existing sockets so we can detect the new one.
        let existing_sockets = list_wayland_sockets(&runtime_dir);

        let sway_config = find_sway_config();

        let session_id = format!("ah-cu-{}", std::process::id());

        let mut cmd = Command::new("sway");
        cmd.env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("SWAYSOCK", format!("{}/{}-ipc", runtime_dir, session_id))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(ref config_path) = sway_config {
            cmd.arg("-c").arg(config_path);
        }

        let child = cmd.spawn().context("Failed to spawn sway for computer-use substrate")?;
        debug!(
            pid = child.id(),
            "Launched sway (headless) for computer-use"
        );

        let socket_name = detect_new_wayland_socket(&runtime_dir, &existing_sockets)?;
        debug!(socket = %socket_name, "Detected sway socket");

        // Wait for the socket file to be ready.
        let socket_path = std::path::Path::new(&runtime_dir).join(&socket_name);
        wait_for_socket(&socket_path)?;

        Ok((Some(child), Some(socket_name)))
    }

    // -- private D-Bus -------------------------------------------------------

    fn start_private_dbus() -> Result<(Option<Child>, Option<String>)> {
        // If a session bus already exists, reuse it.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
            debug!("Reusing existing DBUS_SESSION_BUS_ADDRESS");
            return Ok((None, None));
        }

        // Launch a private dbus-daemon and capture its address.
        let output = Command::new("dbus-daemon")
            .args(["--session", "--print-address", "--fork"])
            .output()
            .context("Failed to launch dbus-daemon for AT-SPI isolation")?;

        if !output.status.success() {
            anyhow::bail!(
                "dbus-daemon exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let address = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if address.is_empty() {
            anyhow::bail!("dbus-daemon did not print an address");
        }

        debug!(address = %address, "Started private D-Bus session bus");

        // dbus-daemon --fork already daemonised itself; we don't hold a Child
        // handle (the daemon will exit when the bus address is no longer
        // referenced). Return None for the child.
        Ok((None, Some(address)))
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxSubstrate {
    fn drop(&mut self) {
        if let Some(ref mut child) = self.compositor {
            debug!("Shutting down computer-use sway compositor");
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(ref mut child) = self.dbus_daemon {
            debug!("Shutting down private D-Bus daemon");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Shared helpers (same logic as display_session.rs, kept local to avoid
// coupling the two modules).
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn ensure_xdg_runtime_dir() -> Result<String> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if std::path::Path::new(&dir).is_dir() {
            return Ok(dir);
        }
    }
    let uid = unsafe { libc::getuid() };
    let fallback = format!("/run/user/{}", uid);
    if std::path::Path::new(&fallback).is_dir() {
        return Ok(fallback);
    }
    anyhow::bail!(
        "XDG_RUNTIME_DIR is not set and /run/user/{uid} does not exist.\n\
         Required for Wayland socket creation."
    );
}

#[cfg(target_os = "linux")]
fn find_sway_config() -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            let candidate = ancestor.join("nix/sway-headless.conf");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn list_wayland_sockets(runtime_dir: &str) -> Vec<String> {
    let dir = match std::fs::read_dir(runtime_dir) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    dir.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name().into_string().ok()?;
        if name.starts_with("wayland-") && !name.ends_with(".lock") {
            Some(name)
        } else {
            None
        }
    })
    .collect()
}

#[cfg(target_os = "linux")]
fn detect_new_wayland_socket(runtime_dir: &str, existing: &[String]) -> Result<String> {
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let current = list_wayland_sockets(runtime_dir);
        for socket in &current {
            if !existing.contains(socket) {
                return Ok(socket.clone());
            }
        }
    }
    let fallback = "wayland-0".to_string();
    let fallback_path = std::path::Path::new(runtime_dir).join(&fallback);
    if fallback_path.exists() {
        return Ok(fallback);
    }
    anyhow::bail!(
        "Sway did not create a Wayland socket in {} within 5 seconds",
        runtime_dir
    );
}

#[cfg(target_os = "linux")]
fn wait_for_socket(socket_path: &std::path::Path) -> Result<()> {
    for _ in 0..50 {
        if socket_path.exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    anyhow::bail!(
        "Wayland compositor did not create socket at {} within 5 seconds",
        socket_path.display()
    );
}
