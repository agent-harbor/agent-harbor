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
use std::os::unix::fs::{FileTypeExt, MetadataExt};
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
    /// - A nested compositor is started by default so desktop automation does
    ///   not inspect or drive the user's host desktop.
    /// - A private D-Bus session bus is started by default so AT-SPI traffic is
    ///   isolated from the user's desktop.
    pub fn bootstrap() -> Result<Self> {
        let (dbus_daemon, dbus_addr) = Self::start_private_dbus()?;
        let (compositor, wayland_display) = Self::ensure_compositor(dbus_addr.as_deref())?;

        Ok(Self {
            compositor,
            wayland_display,
            dbus_daemon,
            dbus_session_bus_address: dbus_addr,
        })
    }

    /// Apply the substrate's environment to a child [`Command`].
    pub fn apply_env(&self, cmd: &mut Command) {
        remove_host_accessibility_env(cmd);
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
        remove_host_accessibility_env_tokio(cmd);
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

    fn ensure_compositor(
        dbus_session_bus_address: Option<&str>,
    ) -> Result<(Option<Child>, Option<String>)> {
        if env_flag_enabled("AH_DESKTOP_REUSE_HOST_DISPLAY") {
            if let Some(existing) = std::env::var_os("WAYLAND_DISPLAY") {
                debug!(
                    "Reusing existing WAYLAND_DISPLAY because AH_DESKTOP_REUSE_HOST_DISPLAY is enabled"
                );
                return Ok((None, Some(existing.to_string_lossy().into_owned())));
            }
            if std::env::var_os("DISPLAY").is_some() {
                debug!(
                    "Reusing existing X11 DISPLAY because AH_DESKTOP_REUSE_HOST_DISPLAY is enabled"
                );
                return Ok((None, None));
            }
        }

        let runtime_dir = ensure_xdg_runtime_dir()?;

        let existing_sockets = list_wayland_sockets(&runtime_dir);
        let sway_config = find_sway_config();

        let session_id = format!(
            "ah-cu-{}-{}",
            std::process::id(),
            &uuid::Uuid::now_v7().simple().to_string()[..12]
        );
        let sway_log_path = process_log_path(&session_id, "sway");
        let stdout = open_process_log(&sway_log_path)?;
        let stderr = stdout
            .try_clone()
            .with_context(|| format!("clone sway log {}", sway_log_path.display()))?;

        let mut cmd = Command::new("sway");
        configure_compositor_env(
            &mut cmd,
            &runtime_dir,
            &session_id,
            dbus_session_bus_address,
        );
        cmd.stdin(Stdio::null()).stdout(Stdio::from(stdout)).stderr(Stdio::from(stderr));

        if let Some(ref config_path) = sway_config {
            cmd.arg("-c").arg(config_path);
        }

        let child = cmd.spawn().context("Failed to spawn sway for computer-use substrate")?;
        debug!(
            pid = child.id(),
            "Launched sway (headless) for computer-use"
        );

        let socket_name = match detect_new_wayland_socket(&runtime_dir, &existing_sockets) {
            Ok(socket_name) => socket_name,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).with_context(|| {
                    format!(
                        "headless sway did not publish a new Wayland socket; sway log: {}{}",
                        sway_log_path.display(),
                        format_log_tail(&sway_log_path)
                    )
                });
            }
        };

        // Wait for the socket file to be ready.
        let socket_path = std::path::Path::new(&runtime_dir).join(&socket_name);
        if let Err(error) = wait_for_socket(&socket_path) {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(error).with_context(|| {
                format!(
                    "headless sway did not publish its Wayland socket; sway log: {}{}",
                    sway_log_path.display(),
                    format_log_tail(&sway_log_path)
                )
            });
        }
        debug!(socket = %socket_name, "Detected sway socket");

        Ok((Some(child), Some(socket_name)))
    }

    // -- private D-Bus -------------------------------------------------------

    fn start_private_dbus() -> Result<(Option<Child>, Option<String>)> {
        if env_flag_enabled("AH_DESKTOP_REUSE_HOST_DBUS")
            && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        {
            debug!(
                "Reusing existing DBUS_SESSION_BUS_ADDRESS because AH_DESKTOP_REUSE_HOST_DBUS is enabled"
            );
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
fn env_flag_enabled(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref(),
        Some("1" | "true" | "TRUE" | "yes" | "YES" | "on" | "ON")
    )
}

#[cfg(target_os = "linux")]
fn remove_host_accessibility_env(cmd: &mut Command) {
    // Host desktops often disable AT-SPI for non-interactive shells. The
    // isolated session must not inherit that choice, otherwise screenshots
    // work but semantic accessibility queries return an empty tree.
    cmd.env_remove("NO_AT_BRIDGE");
    cmd.env_remove("GTK_A11Y");
}

#[cfg(target_os = "linux")]
fn remove_host_accessibility_env_tokio(cmd: &mut tokio::process::Command) {
    cmd.env_remove("NO_AT_BRIDGE");
    cmd.env_remove("GTK_A11Y");
}

#[cfg(target_os = "linux")]
fn configure_compositor_env(
    cmd: &mut Command,
    runtime_dir: &str,
    session_id: &str,
    dbus_session_bus_address: Option<&str>,
) {
    remove_host_accessibility_env(cmd);
    cmd.env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("SWAYSOCK", format!("{runtime_dir}/{session_id}-ipc"))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY");

    if let Some(address) = dbus_session_bus_address {
        cmd.env("DBUS_SESSION_BUS_ADDRESS", address);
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
#[derive(Debug, Clone, PartialEq, Eq)]
struct WaylandSocket {
    name: String,
    dev: u64,
    ino: u64,
}

#[cfg(target_os = "linux")]
fn list_wayland_sockets(runtime_dir: &str) -> Vec<WaylandSocket> {
    let dir = match std::fs::read_dir(runtime_dir) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    dir.filter_map(|entry| {
        let entry = entry.ok()?;
        let file_type = entry.file_type().ok()?;
        if !file_type.is_socket() {
            return None;
        }
        let name = entry.file_name().into_string().ok()?;
        if name.starts_with("wayland-") && !name.ends_with(".lock") {
            let metadata = entry.metadata().ok()?;
            Some(WaylandSocket {
                name,
                dev: metadata.dev(),
                ino: metadata.ino(),
            })
        } else {
            None
        }
    })
    .collect()
}

#[cfg(target_os = "linux")]
fn detect_new_wayland_socket(runtime_dir: &str, existing: &[WaylandSocket]) -> Result<String> {
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let current = list_wayland_sockets(runtime_dir);
        if let Some(socket) = find_new_or_replaced_wayland_socket(existing, &current) {
            return Ok(socket);
        }
    }
    anyhow::bail!(
        "Sway did not create a new Wayland socket in {} within 5 seconds",
        runtime_dir
    );
}

#[cfg(target_os = "linux")]
fn find_new_or_replaced_wayland_socket(
    existing: &[WaylandSocket],
    current: &[WaylandSocket],
) -> Option<String> {
    current
        .iter()
        .find(|socket| {
            existing.iter().all(|old| {
                old.name != socket.name || old.dev != socket.dev || old.ino != socket.ino
            })
        })
        .map(|socket| socket.name.clone())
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

#[cfg(target_os = "linux")]
fn process_log_path(session_id: &str, process_name: &str) -> std::path::PathBuf {
    std::env::temp_dir()
        .join("ah-desktop-lifecycle-logs")
        .join(format!("{session_id}-{process_name}.log"))
}

#[cfg(target_os = "linux")]
fn open_process_log(path: &std::path::Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create process log directory {}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open process log {}", path.display()))
}

#[cfg(target_os = "linux")]
fn format_log_tail(path: &std::path::Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let start = bytes.len().saturating_sub(4096);
    let tail = String::from_utf8_lossy(&bytes[start..]);
    format!("\n--- sway log tail ---\n{tail}")
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn test_log_path(test_name: &str) -> std::path::PathBuf {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("desktop-linux-substrate");
        std::fs::create_dir_all(&log_dir).expect("create log dir");
        log_dir.join(format!(
            "{}-{}-{}.log",
            test_name,
            std::process::id(),
            LOG_COUNTER.fetch_add(1, Ordering::SeqCst)
        ))
    }

    fn wayland_socket(name: &str, dev: u64, ino: u64) -> WaylandSocket {
        WaylandSocket {
            name: name.to_string(),
            dev,
            ino,
        }
    }

    fn explicit_env(cmd: &Command, name: &str) -> Option<Option<String>> {
        cmd.get_envs().find_map(|(key, value)| {
            (key == name).then(|| value.map(|value| value.to_string_lossy().into_owned()))
        })
    }

    fn explicit_env_value(cmd: &Command, name: &str) -> Option<String> {
        explicit_env(cmd, name).flatten()
    }

    #[test]
    fn test_configure_compositor_env_uses_private_accessibility_bus() {
        let log_path =
            test_log_path("test_configure_compositor_env_uses_private_accessibility_bus");
        let mut cmd = Command::new("true");
        cmd.env("WAYLAND_DISPLAY", "host-wayland")
            .env("DISPLAY", ":42")
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("NO_AT_BRIDGE", "1")
            .env("GTK_A11Y", "none");

        configure_compositor_env(
            &mut cmd,
            "/tmp/ah-runtime",
            "ah-cu-test",
            Some("unix:path=/tmp/ah-private-bus"),
        );

        let diagnostics = format!(
            "wlr={:?}\nrenderer={:?}\nruntime={:?}\nswaysock={:?}\ndbus={:?}\nwayland={:?}\ndisplay={:?}\nno_at_bridge={:?}\ngtk_a11y={:?}\n",
            explicit_env(&cmd, "WLR_BACKENDS"),
            explicit_env(&cmd, "WLR_RENDERER"),
            explicit_env(&cmd, "XDG_RUNTIME_DIR"),
            explicit_env(&cmd, "SWAYSOCK"),
            explicit_env(&cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&cmd, "WAYLAND_DISPLAY"),
            explicit_env(&cmd, "DISPLAY"),
            explicit_env(&cmd, "NO_AT_BRIDGE"),
            explicit_env(&cmd, "GTK_A11Y"),
        );
        std::fs::write(&log_path, diagnostics).expect("write log");

        assert_eq!(
            explicit_env_value(&cmd, "WLR_BACKENDS").as_deref(),
            Some("headless")
        );
        assert_eq!(
            explicit_env_value(&cmd, "WLR_RENDERER").as_deref(),
            Some("pixman")
        );
        assert_eq!(
            explicit_env_value(&cmd, "XDG_RUNTIME_DIR").as_deref(),
            Some("/tmp/ah-runtime")
        );
        assert_eq!(
            explicit_env_value(&cmd, "SWAYSOCK").as_deref(),
            Some("/tmp/ah-runtime/ah-cu-test-ipc")
        );
        assert_eq!(
            explicit_env_value(&cmd, "DBUS_SESSION_BUS_ADDRESS").as_deref(),
            Some("unix:path=/tmp/ah-private-bus")
        );
        assert_eq!(explicit_env(&cmd, "WAYLAND_DISPLAY"), Some(None));
        assert_eq!(explicit_env(&cmd, "DISPLAY"), Some(None));
        assert_eq!(explicit_env(&cmd, "NO_AT_BRIDGE"), Some(None));
        assert_eq!(explicit_env(&cmd, "GTK_A11Y"), Some(None));
    }

    #[test]
    fn test_apply_env_removes_host_accessibility_disablers() {
        let log_path = test_log_path("test_apply_env_removes_host_accessibility_disablers");
        let substrate = LinuxSubstrate {
            compositor: None,
            wayland_display: Some("wayland-ah-test".to_string()),
            dbus_daemon: None,
            dbus_session_bus_address: Some("unix:path=/tmp/ah-private-bus".to_string()),
        };
        let mut cmd = Command::new("true");
        cmd.env("DISPLAY", ":42")
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("NO_AT_BRIDGE", "1")
            .env("GTK_A11Y", "none");

        substrate.apply_env(&mut cmd);

        let diagnostics = format!(
            "wayland={:?}\nxdg={:?}\ndbus={:?}\ndisplay={:?}\nno_at_bridge={:?}\ngtk_a11y={:?}\n",
            explicit_env(&cmd, "WAYLAND_DISPLAY"),
            explicit_env(&cmd, "XDG_SESSION_TYPE"),
            explicit_env(&cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&cmd, "DISPLAY"),
            explicit_env(&cmd, "NO_AT_BRIDGE"),
            explicit_env(&cmd, "GTK_A11Y"),
        );
        std::fs::write(&log_path, diagnostics).expect("write log");

        assert_eq!(
            explicit_env_value(&cmd, "WAYLAND_DISPLAY").as_deref(),
            Some("wayland-ah-test")
        );
        assert_eq!(
            explicit_env_value(&cmd, "XDG_SESSION_TYPE").as_deref(),
            Some("wayland")
        );
        assert_eq!(
            explicit_env_value(&cmd, "DBUS_SESSION_BUS_ADDRESS").as_deref(),
            Some("unix:path=/tmp/ah-private-bus")
        );
        assert_eq!(explicit_env(&cmd, "DISPLAY"), Some(None));
        assert_eq!(explicit_env(&cmd, "NO_AT_BRIDGE"), Some(None));
        assert_eq!(explicit_env(&cmd, "GTK_A11Y"), Some(None));
    }

    #[test]
    fn test_find_new_wayland_socket_detects_added_socket() {
        let log_path = test_log_path("test_find_new_wayland_socket_detects_added_socket");
        let existing = vec![wayland_socket("wayland-0", 1, 10)];
        let current = vec![
            wayland_socket("wayland-0", 1, 10),
            wayland_socket("wayland-1", 1, 11),
        ];
        let result = find_new_or_replaced_wayland_socket(&existing, &current);
        std::fs::write(&log_path, format!("result={result:?}\n")).expect("write log");
        assert_eq!(result.as_deref(), Some("wayland-1"));
    }

    #[test]
    fn test_find_new_wayland_socket_detects_replaced_stale_socket() {
        let log_path = test_log_path("test_find_new_wayland_socket_detects_replaced_stale_socket");
        let existing = vec![wayland_socket("wayland-1", 1, 10)];
        let current = vec![wayland_socket("wayland-1", 1, 99)];
        let result = find_new_or_replaced_wayland_socket(&existing, &current);
        std::fs::write(&log_path, format!("result={result:?}\n")).expect("write log");
        assert_eq!(result.as_deref(), Some("wayland-1"));
    }

    #[test]
    fn test_find_new_wayland_socket_does_not_reuse_live_host_socket() {
        let log_path =
            test_log_path("test_find_new_wayland_socket_does_not_reuse_live_host_socket");
        let existing = vec![wayland_socket("wayland-0", 1, 10)];
        let current = vec![wayland_socket("wayland-0", 1, 10)];
        let result = find_new_or_replaced_wayland_socket(&existing, &current);
        std::fs::write(&log_path, format!("result={result:?}\n")).expect("write log");
        assert_eq!(result, None);
    }
}
