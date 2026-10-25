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
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "linux")]
use tracing::debug;
#[cfg(target_os = "linux")]
use wait_timeout::ChildExt;

/// An isolated Linux desktop session for computer-use automation.
///
/// Manages the lifecycle of:
/// - A headless sway compositor providing `WAYLAND_DISPLAY`
/// - A private D-Bus session bus for AT-SPI
#[cfg(target_os = "linux")]
pub struct LinuxSubstrate {
    /// Session-scoped XDG runtime directory. `None` only when both the host
    /// display and host D-Bus were explicitly selected for reuse.
    runtime_dir: Option<tempfile::TempDir>,
    /// The `XDG_RUNTIME_DIR` passed to every process in the managed desktop.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// The sway compositor child process.
    compositor: Option<Child>,
    /// The bundled sway config, retained so runtime config reloads keep working.
    sway_config: Option<crate::headless_sway::MaterializedSwayConfig>,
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
        let reuse_host_display = reuse_host_display_requested();
        let reuse_host_dbus = reuse_host_dbus_requested();
        let host_runtime_dir = existing_xdg_runtime_dir();
        let runtime_dir = if reuse_host_display && reuse_host_dbus {
            None
        } else {
            Some(create_private_runtime_dir(host_runtime_dir.as_deref())?)
        };
        let xdg_runtime_dir = runtime_dir
            .as_ref()
            .map(|runtime| runtime.path().to_path_buf())
            .or(host_runtime_dir.clone());
        let session_id = format!(
            "ah-cu-{}-{}",
            std::process::id(),
            &uuid::Uuid::now_v7().simple().to_string()[..12]
        );

        // Build the owner incrementally. If either process fails to start,
        // `Drop` reaps anything already running before removing the runtime.
        let mut substrate = Self {
            runtime_dir,
            xdg_runtime_dir,
            compositor: None,
            sway_config: None,
            wayland_display: None,
            dbus_daemon: None,
            dbus_session_bus_address: None,
        };
        substrate.start_private_dbus(reuse_host_dbus, &session_id)?;
        substrate.ensure_compositor(
            reuse_host_display,
            host_runtime_dir.as_deref(),
            &session_id,
        )?;
        Ok(substrate)
    }

    /// Attach to the desktop session that is already running.
    ///
    /// The counterpart to [`Self::bootstrap`]: instead of starting a nested
    /// compositor and a private AT-SPI bus, adopt the operator's own
    /// `WAYLAND_DISPLAY`/`DISPLAY` and session bus. Automation then drives the
    /// desktop the operator can see — which is the point, and the risk.
    ///
    /// Fails when no session is reachable rather than silently falling back to
    /// an isolated one, because a caller that asked for the local desktop and
    /// silently got a headless nested session would "succeed" while automating
    /// a screen nobody is looking at.
    pub fn attach_local() -> Result<Self> {
        let wayland_display = std::env::var("WAYLAND_DISPLAY").ok().filter(|v| !v.is_empty());
        let x11_display = std::env::var("DISPLAY").ok().filter(|v| !v.is_empty());
        let xdg_runtime_dir = existing_xdg_runtime_dir();
        let dbus_session_bus_address =
            std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().filter(|v| !v.is_empty());

        Self::attach_local_from_environment(
            wayland_display,
            x11_display,
            xdg_runtime_dir,
            dbus_session_bus_address,
        )
    }

    fn attach_local_from_environment(
        wayland_display: Option<String>,
        x11_display: Option<String>,
        xdg_runtime_dir: Option<PathBuf>,
        dbus_session_bus_address: Option<String>,
    ) -> Result<Self> {
        if wayland_display.is_none() && x11_display.is_none() {
            anyhow::bail!(
                "local desktop mode needs a running desktop session, but neither \
                 WAYLAND_DISPLAY nor DISPLAY is set.\n\
                 Run this from inside your graphical session, or drop \
                 AH_DESKTOP_SESSION_BACKEND=local to bootstrap an isolated \
                 nested session instead."
            );
        }

        if dbus_session_bus_address.is_none() {
            debug!(
                "local desktop mode: DBUS_SESSION_BUS_ADDRESS is unset; AT-SPI queries \
                 may fail without a session bus"
            );
        }

        debug!(
            "attaching to the local desktop session (wayland={:?}, x11={:?})",
            wayland_display, x11_display
        );

        Ok(Self {
            // Nothing was spawned, so nothing is torn down on drop: the
            // operator's compositor and bus outlive this process.
            runtime_dir: None,
            xdg_runtime_dir,
            compositor: None,
            sway_config: None,
            wayland_display,
            dbus_daemon: None,
            dbus_session_bus_address,
        })
    }

    /// Apply the substrate's environment to a child [`Command`].
    pub fn apply_env(&self, cmd: &mut Command) {
        remove_host_accessibility_env(cmd);
        if let Some(ref runtime_dir) = self.xdg_runtime_dir {
            cmd.env("XDG_RUNTIME_DIR", runtime_dir);
        } else {
            cmd.env_remove("XDG_RUNTIME_DIR");
        }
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
        if let Some(ref runtime_dir) = self.xdg_runtime_dir {
            cmd.env("XDG_RUNTIME_DIR", runtime_dir);
        } else {
            cmd.env_remove("XDG_RUNTIME_DIR");
        }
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
        if let Some(ref runtime_dir) = self.xdg_runtime_dir {
            env.insert(
                "XDG_RUNTIME_DIR".into(),
                runtime_dir.to_string_lossy().into_owned().into(),
            );
        }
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
        &mut self,
        reuse_host_display: bool,
        host_runtime_dir: Option<&Path>,
        session_id: &str,
    ) -> Result<()> {
        if reuse_host_display {
            if let Some(existing) = std::env::var_os("WAYLAND_DISPLAY") {
                let existing = PathBuf::from(existing);
                let display = if existing.is_absolute() || self.runtime_dir.is_none() {
                    existing
                } else {
                    host_runtime_dir
                        .context(
                            "AH_DESKTOP_REUSE_HOST_DISPLAY selected a relative WAYLAND_DISPLAY but no host XDG_RUNTIME_DIR is available",
                        )?
                        .join(existing)
                };
                debug!(
                    "Reusing existing WAYLAND_DISPLAY because AH_DESKTOP_REUSE_HOST_DISPLAY is enabled"
                );
                self.wayland_display = Some(display.to_string_lossy().into_owned());
                return Ok(());
            }
            if std::env::var_os("DISPLAY").is_some() {
                debug!(
                    "Reusing existing X11 DISPLAY because AH_DESKTOP_REUSE_HOST_DISPLAY is enabled"
                );
                return Ok(());
            }
        }

        let runtime_dir = self
            .xdg_runtime_dir
            .as_deref()
            .context("managed compositor requires a private XDG runtime directory")?;

        let existing_sockets = list_wayland_sockets(runtime_dir);
        let sway_config = crate::headless_sway::materialize_sway_config(runtime_dir)?;
        let sway_log_path = process_log_path(session_id, "sway");
        let stdout = open_process_log(&sway_log_path)?;
        let stderr = stdout
            .try_clone()
            .with_context(|| format!("clone sway log {}", sway_log_path.display()))?;

        let mut cmd = Command::new("sway");
        configure_compositor_env(
            &mut cmd,
            runtime_dir,
            session_id,
            self.dbus_session_bus_address.as_deref(),
        );
        cmd.stdin(Stdio::null()).stdout(Stdio::from(stdout)).stderr(Stdio::from(stderr));

        cmd.arg("-c").arg(sway_config.path());

        let child = cmd.spawn().context("Failed to spawn sway for computer-use substrate")?;
        debug!(
            pid = child.id(),
            "Launched sway (headless) for computer-use"
        );

        let socket_name = match detect_new_wayland_socket(runtime_dir, &existing_sockets) {
            Ok(socket_name) => socket_name,
            Err(error) => {
                let mut child = child;
                terminate_owned_child(&mut child, "sway compositor");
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
        let socket_path = runtime_dir.join(&socket_name);
        if let Err(error) = wait_for_socket(&socket_path) {
            let mut child = child;
            terminate_owned_child(&mut child, "sway compositor");
            return Err(error).with_context(|| {
                format!(
                    "headless sway did not publish its Wayland socket; sway log: {}{}",
                    sway_log_path.display(),
                    format_log_tail(&sway_log_path)
                )
            });
        }
        debug!(socket = %socket_name, "Detected sway socket");

        self.compositor = Some(child);
        self.sway_config = Some(sway_config);
        // An absolute display path lets clients launched from another process
        // find this session without inheriting its XDG runtime directory.
        self.wayland_display = Some(socket_path.to_string_lossy().into_owned());
        Ok(())
    }

    // -- private D-Bus -------------------------------------------------------

    fn start_private_dbus(&mut self, reuse_host_dbus: bool, session_id: &str) -> Result<()> {
        if reuse_host_dbus {
            let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .context("DBUS_SESSION_BUS_ADDRESS is not valid UTF-8")?;
            debug!(
                "Reusing existing DBUS_SESSION_BUS_ADDRESS because AH_DESKTOP_REUSE_HOST_DBUS is enabled"
            );
            // Capture the explicitly selected bus in the substrate. Child
            // commands otherwise remove inherited host accessibility state,
            // and must then restore this managed replacement just as they do
            // for a bus created by Agent Harbor.
            self.dbus_session_bus_address = Some(address);
            return Ok(());
        }

        let runtime_dir = self
            .xdg_runtime_dir
            .as_deref()
            .context("managed D-Bus requires a private XDG runtime directory")?;
        let socket_path = runtime_dir.join("dbus-session-bus");
        let address = format!("unix:path={}", socket_path.display());
        let log_path = process_log_path(session_id, "dbus");
        let stdout = open_process_log(&log_path)?;
        let stderr = stdout
            .try_clone()
            .with_context(|| format!("clone D-Bus log {}", log_path.display()))?;
        let mut command = Command::new("dbus-daemon");
        command
            .arg(session_bus_config_arg())
            .args(["--nofork", "--nopidfile", "--nosyslog"])
            .arg(format!("--address={address}"))
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AT_SPI_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        let mut child =
            command.spawn().context("Failed to launch dbus-daemon for AT-SPI isolation")?;
        if let Err(error) = wait_for_child_socket(&mut child, &socket_path) {
            terminate_owned_child(&mut child, "private D-Bus daemon");
            return Err(error).with_context(|| {
                format!(
                    "private D-Bus did not publish its socket; D-Bus log: {}",
                    log_path.display()
                )
            });
        }

        debug!(pid = child.id(), address = %address, "Started private D-Bus session bus");
        self.dbus_daemon = Some(child);
        self.dbus_session_bus_address = Some(address);
        Ok(())
    }
}

/// The session-bus config argument for the `dbus-daemon` on PATH.
///
/// `--session` makes dbus-daemon open the session config at the path it was
/// built with. The Nix-built daemon the dev shell provides was built with
/// `sysconfdir=/etc`, so it opens `/etc/dbus-1/session.conf`. NixOS hosts
/// have that file; Debian/Ubuntu hosts ship the session config under
/// `/usr/share/dbus-1` and do not. There the daemon exits 1 ("Failed to open
/// /etc/dbus-1/session.conf") before it creates its socket. Prefer the
/// session config that ships beside the resolved binary
/// (`<prefix>/bin/dbus-daemon` -> `<prefix>/share/dbus-1/session.conf`), and
/// keep `--session` when there is none, as for a distro daemon in `/usr/bin`
/// whose config lives in `/usr/share`.
#[cfg(target_os = "linux")]
fn session_bus_config_arg() -> std::ffi::OsString {
    let bundled = which::which("dbus-daemon")
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .and_then(|binary| {
            binary
                .parent()
                .and_then(Path::parent)
                .map(|prefix| prefix.join("share/dbus-1/session.conf"))
        })
        .filter(|config| config.is_file());
    match bundled {
        Some(config) => {
            let mut arg = std::ffi::OsString::from("--config-file=");
            arg.push(config.as_os_str());
            arg
        }
        None => std::ffi::OsString::from("--session"),
    }
}

#[cfg(target_os = "linux")]
fn reuse_host_display_requested() -> bool {
    env_flag_enabled("AH_DESKTOP_REUSE_HOST_DISPLAY")
        && (std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some())
}

#[cfg(target_os = "linux")]
fn reuse_host_dbus_requested() -> bool {
    env_flag_enabled("AH_DESKTOP_REUSE_HOST_DBUS")
        && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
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
    cmd.env_remove("DBUS_SESSION_BUS_ADDRESS");
    cmd.env_remove("AT_SPI_BUS_ADDRESS");
}

#[cfg(target_os = "linux")]
fn remove_host_accessibility_env_tokio(cmd: &mut tokio::process::Command) {
    cmd.env_remove("NO_AT_BRIDGE");
    cmd.env_remove("GTK_A11Y");
    cmd.env_remove("DBUS_SESSION_BUS_ADDRESS");
    cmd.env_remove("AT_SPI_BUS_ADDRESS");
}

#[cfg(target_os = "linux")]
fn configure_compositor_env(
    cmd: &mut Command,
    runtime_dir: &Path,
    session_id: &str,
    dbus_session_bus_address: Option<&str>,
) {
    remove_host_accessibility_env(cmd);
    cmd.env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("SWAYSOCK", runtime_dir.join(format!("{session_id}-ipc")))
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
            terminate_owned_child(child, "sway compositor");
        }
        self.sway_config.take();
        if let Some(ref mut child) = self.dbus_daemon {
            debug!("Shutting down private D-Bus daemon");
            terminate_owned_child(child, "private D-Bus daemon");
        }
        if let Some(runtime_dir) = self.runtime_dir.take() {
            if let Err(error) = runtime_dir.close() {
                tracing::warn!(%error, "Failed to remove private desktop runtime directory");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Session bootstrap helpers.
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn existing_xdg_runtime_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        if dir.is_dir() {
            return Some(dir);
        }
    }
    let uid = unsafe { libc::getuid() };
    let fallback = PathBuf::from(format!("/run/user/{uid}"));
    if fallback.is_dir() {
        return Some(fallback);
    }
    None
}

#[cfg(target_os = "linux")]
fn create_private_runtime_dir(base: Option<&Path>) -> Result<tempfile::TempDir> {
    let uid = unsafe { libc::getuid() };
    let base = base.with_context(|| {
        format!(
            "XDG_RUNTIME_DIR is not set and /run/user/{uid} does not exist; required for an isolated desktop runtime"
        )
    })?;
    let runtime_dir = tempfile::Builder::new()
        .prefix("ah-desktop-")
        .tempdir_in(base)
        .with_context(|| format!("create private desktop runtime under {}", base.display()))?;
    std::fs::set_permissions(runtime_dir.path(), std::fs::Permissions::from_mode(0o700))
        .with_context(|| {
            format!(
                "set private desktop runtime permissions on {}",
                runtime_dir.path().display()
            )
        })?;
    Ok(runtime_dir)
}

#[cfg(target_os = "linux")]
fn wait_for_child_socket(child: &mut Child, socket_path: &Path) -> Result<()> {
    for _ in 0..50 {
        if socket_path
            .metadata()
            .map(|metadata| metadata.file_type().is_socket())
            .unwrap_or(false)
        {
            return Ok(());
        }
        if let Some(status) = child.try_wait().context("query managed child status")? {
            anyhow::bail!("managed child exited before publishing its socket: {status}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    anyhow::bail!(
        "managed child did not create socket at {} within 1 second",
        socket_path.display()
    )
}

#[cfg(target_os = "linux")]
fn terminate_owned_child(child: &mut Child, label: &str) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }

    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    match child.wait_timeout(std::time::Duration::from_secs(3)) {
        Ok(Some(_)) => return,
        Ok(None) => {
            debug!(pid = child.id(), %label, "Managed child ignored SIGTERM; using SIGKILL")
        }
        Err(error) => debug!(pid = child.id(), %label, %error, "Failed waiting for managed child"),
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WaylandSocket {
    name: String,
    dev: u64,
    ino: u64,
}

#[cfg(target_os = "linux")]
fn list_wayland_sockets(runtime_dir: &Path) -> Vec<WaylandSocket> {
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
fn detect_new_wayland_socket(runtime_dir: &Path, existing: &[WaylandSocket]) -> Result<String> {
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let current = list_wayland_sockets(runtime_dir);
        if let Some(socket) = find_new_or_replaced_wayland_socket(existing, &current) {
            return Ok(socket);
        }
    }
    anyhow::bail!(
        "Sway did not create a new Wayland socket in {} within 5 seconds",
        runtime_dir.display()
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
    use crate::headless_sway::HEADLESS_SWAY_CONFIG;
    use std::io::Write;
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

    fn process_exists(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_private_runtime_dirs_are_unique_and_owner_only() {
        let log_path = test_log_path("test_private_runtime_dirs_are_unique_and_owner_only");
        let base = tempfile::tempdir().expect("runtime base");
        let first = create_private_runtime_dir(Some(base.path())).expect("first private runtime");
        let second = create_private_runtime_dir(Some(base.path())).expect("second private runtime");
        let first_mode = first.path().metadata().expect("first metadata").permissions().mode();
        let second_mode = second.path().metadata().expect("second metadata").permissions().mode();
        let diagnostics = format!(
            "first={}\nsecond={}\nfirst_mode={:o}\nsecond_mode={:o}\nfirst_wayland={}\nsecond_wayland={}\nfirst_atspi={}\nsecond_atspi={}\n",
            first.path().display(),
            second.path().display(),
            first_mode & 0o777,
            second_mode & 0o777,
            first.path().join("wayland-0").display(),
            second.path().join("wayland-0").display(),
            first.path().join("at-spi/bus").display(),
            second.path().join("at-spi/bus").display(),
        );
        std::fs::write(&log_path, diagnostics).expect("write log");

        assert_ne!(first.path(), second.path());
        assert_eq!(first_mode & 0o777, 0o700);
        assert_eq!(second_mode & 0o777, 0o700);
        assert_ne!(
            first.path().join("wayland-0"),
            second.path().join("wayland-0")
        );
        assert_ne!(
            first.path().join("at-spi/bus"),
            second.path().join("at-spi/bus")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_headless_sway_config_is_bundled_into_managed_runtime() {
        let log_path = test_log_path("test_headless_sway_config_is_bundled_into_managed_runtime");
        std::fs::write(&log_path, "starting bundled sway config regression test\n").unwrap_or_else(
            |error| panic!("initialize test log at {}: {error}", log_path.display()),
        );
        let context = || {
            format!(
                "log={} size={} bytes",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            )
        };
        let base = tempfile::tempdir()
            .unwrap_or_else(|error| panic!("create runtime base: {error}; {}", context()));
        let runtime = create_private_runtime_dir(Some(base.path()))
            .unwrap_or_else(|error| panic!("create private runtime: {error:#}; {}", context()));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| writeln!(log, "runtime={}", runtime.path().display()))
            .unwrap_or_else(|error| panic!("record private runtime: {error}; {}", context()));
        let materialized = crate::headless_sway::materialize_sway_config(runtime.path())
            .unwrap_or_else(|error| {
                panic!("materialize bundled sway config: {error:#}; {}", context())
            });
        let config_path = materialized.path().to_path_buf();
        let config = std::fs::read_to_string(&config_path).unwrap_or_else(|error| {
            panic!("read materialized sway config: {error}; {}", context())
        });
        let mode = config_path
            .metadata()
            .unwrap_or_else(|error| panic!("read sway config metadata: {error}; {}", context()))
            .permissions()
            .mode()
            & 0o777;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| {
                writeln!(
                    log,
                    "config={}\nmode={mode:o}\nbytes={}",
                    config_path.display(),
                    config.len()
                )
            })
            .unwrap_or_else(|error| panic!("append test diagnostics: {error}; {}", context()));

        assert_eq!(
            config,
            HEADLESS_SWAY_CONFIG,
            "materialized config differs from bundled bytes; {}",
            context()
        );
        assert_eq!(
            mode,
            0o600,
            "materialized config is not owner-only; {}",
            context()
        );
        assert!(
            config.contains("output HEADLESS-1"),
            "materialized config is missing HEADLESS-1; {}",
            context()
        );
        assert!(
            config.contains("mode 1920x1080@60Hz"),
            "materialized config is missing the specified mode; {}",
            context()
        );

        let concurrent = crate::headless_sway::materialize_sway_config(runtime.path())
            .unwrap_or_else(|error| {
                panic!(
                    "materialize concurrent sway config: {error:#}; {}",
                    context()
                )
            });
        let concurrent_path = concurrent.path().to_path_buf();
        assert_ne!(
            concurrent_path,
            config_path,
            "concurrent compositors must not share a config path; {}",
            context()
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap_or_else(|error| {
                panic!("reread materialized config: {error}; {}", context())
            }),
            HEADLESS_SWAY_CONFIG,
            "creating a concurrent config must preserve the first config; {}",
            context()
        );
        drop(concurrent);
        assert!(
            !concurrent_path.exists(),
            "dropping a managed config must remove {}; {}",
            concurrent_path.display(),
            context()
        );
        drop(materialized);
        assert!(
            !config_path.exists(),
            "dropping a managed config must remove {}; {}",
            config_path.display(),
            context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_drop_reaps_owned_dbus_and_removes_runtime() {
        let log_path = test_log_path("test_drop_reaps_owned_dbus_and_removes_runtime");
        let base = tempfile::tempdir().expect("runtime base");
        let runtime = create_private_runtime_dir(Some(base.path())).expect("private runtime");
        let runtime_path = runtime.path().to_path_buf();
        let mut substrate = LinuxSubstrate {
            runtime_dir: Some(runtime),
            xdg_runtime_dir: Some(runtime_path.clone()),
            compositor: None,
            sway_config: None,
            wayland_display: None,
            dbus_daemon: None,
            dbus_session_bus_address: None,
        };
        substrate
            .start_private_dbus(false, "ah-cu-owned-dbus-test")
            .expect("start private D-Bus");
        let dbus_pid = substrate.dbus_daemon.as_ref().expect("owned D-Bus child").id();
        let dbus_address =
            substrate.dbus_session_bus_address.clone().expect("private D-Bus address");
        std::fs::write(
            &log_path,
            format!(
                "runtime={}\ndbus_pid={dbus_pid}\ndbus_address={dbus_address}\n",
                runtime_path.display()
            ),
        )
        .expect("write log");
        assert!(process_exists(dbus_pid));
        assert!(runtime_path.join("dbus-session-bus").exists());

        drop(substrate);

        assert!(
            !process_exists(dbus_pid),
            "owned D-Bus pid {dbus_pid} must be reaped; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            !runtime_path.exists(),
            "private runtime must be removed after owned children exit; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_drop_preserves_explicitly_reused_host_resources() {
        let log_path = test_log_path("test_drop_preserves_explicitly_reused_host_resources");
        let host_runtime = tempfile::tempdir().expect("host runtime");
        let sentinel = host_runtime.path().join("host-sentinel");
        std::fs::write(&sentinel, "host-owned").expect("host sentinel");
        let mut host_dbus = Command::new("sleep").arg("30").spawn().expect("host D-Bus stand-in");
        let host_pid = host_dbus.id();
        let substrate = LinuxSubstrate {
            runtime_dir: None,
            xdg_runtime_dir: Some(host_runtime.path().to_path_buf()),
            compositor: None,
            sway_config: None,
            wayland_display: Some("wayland-host".to_string()),
            dbus_daemon: None,
            dbus_session_bus_address: Some("unix:path=/tmp/host-owned-bus".to_string()),
        };
        std::fs::write(
            &log_path,
            format!(
                "host_runtime={}\nhost_pid={host_pid}\n",
                host_runtime.path().display()
            ),
        )
        .expect("write log");

        drop(substrate);

        assert!(sentinel.exists(), "reused host runtime must not be removed");
        assert!(
            process_exists(host_pid),
            "reused host D-Bus must not be signalled"
        );
        let _ = host_dbus.kill();
        let _ = host_dbus.wait();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_attach_local_preserves_host_runtime_without_owning_it() {
        let log_path = test_log_path("test_attach_local_preserves_host_runtime_without_owning_it");
        let host_runtime = tempfile::tempdir().expect("host runtime");
        let runtime_path = host_runtime.path().to_path_buf();
        let sentinel = runtime_path.join("host-sentinel");
        std::fs::write(&sentinel, "host-owned").expect("host sentinel");
        let substrate = LinuxSubstrate::attach_local_from_environment(
            Some("wayland-host".to_string()),
            None,
            Some(runtime_path.clone()),
            Some("unix:path=/tmp/host-owned-bus".to_string()),
        )
        .expect("attach to local desktop");

        assert!(
            substrate.runtime_dir.is_none(),
            "host runtime must not be owned"
        );
        assert_eq!(substrate.xdg_runtime_dir.as_ref(), Some(&runtime_path));
        assert_eq!(substrate.wayland_display.as_deref(), Some("wayland-host"));
        assert!(substrate.compositor.is_none());
        assert!(substrate.dbus_daemon.is_none());

        let mut command = Command::new("true");
        substrate.apply_env(&mut command);
        std::fs::write(
            &log_path,
            format!(
                "runtime={}\nowned={}\nwayland={:?}\ndbus={:?}\n",
                runtime_path.display(),
                substrate.runtime_dir.is_some(),
                explicit_env(&command, "WAYLAND_DISPLAY"),
                explicit_env(&command, "DBUS_SESSION_BUS_ADDRESS"),
            ),
        )
        .expect("write log");
        assert_eq!(
            explicit_env_value(&command, "XDG_RUNTIME_DIR").as_deref(),
            Some(runtime_path.to_string_lossy().as_ref())
        );
        assert_eq!(
            explicit_env_value(&command, "DBUS_SESSION_BUS_ADDRESS").as_deref(),
            Some("unix:path=/tmp/host-owned-bus")
        );

        drop(substrate);
        assert!(
            runtime_path.exists() && sentinel.exists(),
            "dropping a local attachment must preserve the host runtime; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_configure_compositor_env_uses_private_accessibility_bus() {
        let log_path =
            test_log_path("test_configure_compositor_env_uses_private_accessibility_bus");
        let mut cmd = Command::new("true");
        cmd.env("WAYLAND_DISPLAY", "host-wayland")
            .env("DISPLAY", ":42")
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("AT_SPI_BUS_ADDRESS", "host-at-spi-bus")
            .env("NO_AT_BRIDGE", "1")
            .env("GTK_A11Y", "none");

        configure_compositor_env(
            &mut cmd,
            Path::new("/tmp/ah-runtime"),
            "ah-cu-test",
            Some("unix:path=/tmp/ah-private-bus"),
        );
        let mut no_bus_cmd = Command::new("true");
        no_bus_cmd
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("AT_SPI_BUS_ADDRESS", "host-at-spi-bus");
        configure_compositor_env(
            &mut no_bus_cmd,
            Path::new("/tmp/ah-runtime-no-bus"),
            "ah-cu-test-no-bus",
            None,
        );

        let diagnostics = format!(
            "wlr={:?}\nrenderer={:?}\nruntime={:?}\nswaysock={:?}\ndbus={:?}\natspi={:?}\nwayland={:?}\ndisplay={:?}\nno_at_bridge={:?}\ngtk_a11y={:?}\nno_private_dbus={:?}\nno_private_atspi={:?}\n",
            explicit_env(&cmd, "WLR_BACKENDS"),
            explicit_env(&cmd, "WLR_RENDERER"),
            explicit_env(&cmd, "XDG_RUNTIME_DIR"),
            explicit_env(&cmd, "SWAYSOCK"),
            explicit_env(&cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&cmd, "AT_SPI_BUS_ADDRESS"),
            explicit_env(&cmd, "WAYLAND_DISPLAY"),
            explicit_env(&cmd, "DISPLAY"),
            explicit_env(&cmd, "NO_AT_BRIDGE"),
            explicit_env(&cmd, "GTK_A11Y"),
            explicit_env(&no_bus_cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&no_bus_cmd, "AT_SPI_BUS_ADDRESS"),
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
        assert_eq!(
            explicit_env(&cmd, "AT_SPI_BUS_ADDRESS"),
            Some(None),
            "compositor must not inherit the host AT-SPI bus; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(&no_bus_cmd, "DBUS_SESSION_BUS_ADDRESS"),
            Some(None),
            "compositor must not fall back to the host D-Bus when no private bus is available; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(&no_bus_cmd, "AT_SPI_BUS_ADDRESS"),
            Some(None),
            "compositor without a private D-Bus must also remove the host AT-SPI bus; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_env_removes_host_accessibility_disablers() {
        let log_path = test_log_path("test_apply_env_removes_host_accessibility_disablers");
        let substrate = LinuxSubstrate {
            runtime_dir: None,
            xdg_runtime_dir: Some(PathBuf::from("/tmp/ah-runtime")),
            compositor: None,
            sway_config: None,
            wayland_display: Some("wayland-ah-test".to_string()),
            dbus_daemon: None,
            dbus_session_bus_address: Some("unix:path=/tmp/ah-private-bus".to_string()),
        };
        let mut cmd = Command::new("true");
        cmd.env("DISPLAY", ":42")
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("AT_SPI_BUS_ADDRESS", "host-at-spi-bus")
            .env("NO_AT_BRIDGE", "1")
            .env("GTK_A11Y", "none");

        substrate.apply_env(&mut cmd);
        let mcp_env = substrate.env_vars();
        let substrate_without_bus = LinuxSubstrate {
            runtime_dir: None,
            xdg_runtime_dir: Some(PathBuf::from("/tmp/ah-runtime-no-bus")),
            compositor: None,
            sway_config: None,
            wayland_display: Some("wayland-ah-test-no-bus".to_string()),
            dbus_daemon: None,
            dbus_session_bus_address: None,
        };
        let mut no_bus_cmd = Command::new("true");
        no_bus_cmd
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("AT_SPI_BUS_ADDRESS", "host-at-spi-bus");
        substrate_without_bus.apply_env(&mut no_bus_cmd);
        let mut no_bus_tokio_cmd = tokio::process::Command::new("true");
        no_bus_tokio_cmd
            .env("DBUS_SESSION_BUS_ADDRESS", "host-bus")
            .env("AT_SPI_BUS_ADDRESS", "host-at-spi-bus");
        substrate_without_bus.apply_env_tokio(&mut no_bus_tokio_cmd);

        let diagnostics = format!(
            "wayland={:?}\nxdg_session={:?}\nxdg_runtime={:?}\ndbus={:?}\natspi={:?}\ndisplay={:?}\nno_at_bridge={:?}\ngtk_a11y={:?}\nno_private_dbus={:?}\nno_private_atspi={:?}\nno_private_runtime={:?}\nno_private_tokio_dbus={:?}\nno_private_tokio_atspi={:?}\nno_private_tokio_runtime={:?}\n",
            explicit_env(&cmd, "WAYLAND_DISPLAY"),
            explicit_env(&cmd, "XDG_SESSION_TYPE"),
            explicit_env(&cmd, "XDG_RUNTIME_DIR"),
            explicit_env(&cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&cmd, "AT_SPI_BUS_ADDRESS"),
            explicit_env(&cmd, "DISPLAY"),
            explicit_env(&cmd, "NO_AT_BRIDGE"),
            explicit_env(&cmd, "GTK_A11Y"),
            explicit_env(&no_bus_cmd, "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(&no_bus_cmd, "AT_SPI_BUS_ADDRESS"),
            explicit_env(&no_bus_cmd, "XDG_RUNTIME_DIR"),
            explicit_env(no_bus_tokio_cmd.as_std(), "DBUS_SESSION_BUS_ADDRESS"),
            explicit_env(no_bus_tokio_cmd.as_std(), "AT_SPI_BUS_ADDRESS"),
            explicit_env(no_bus_tokio_cmd.as_std(), "XDG_RUNTIME_DIR"),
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
            explicit_env_value(&cmd, "XDG_RUNTIME_DIR").as_deref(),
            Some("/tmp/ah-runtime")
        );
        assert_eq!(
            explicit_env_value(&cmd, "DBUS_SESSION_BUS_ADDRESS").as_deref(),
            Some("unix:path=/tmp/ah-private-bus")
        );
        assert_eq!(mcp_env["XDG_RUNTIME_DIR"], "/tmp/ah-runtime");
        assert_eq!(mcp_env["WAYLAND_DISPLAY"], "wayland-ah-test");
        assert_eq!(
            mcp_env["DBUS_SESSION_BUS_ADDRESS"],
            "unix:path=/tmp/ah-private-bus"
        );
        assert_eq!(explicit_env(&cmd, "DISPLAY"), Some(None));
        assert_eq!(explicit_env(&cmd, "NO_AT_BRIDGE"), Some(None));
        assert_eq!(explicit_env(&cmd, "GTK_A11Y"), Some(None));
        assert_eq!(
            explicit_env(&cmd, "AT_SPI_BUS_ADDRESS"),
            Some(None),
            "substrate child must not inherit the host AT-SPI bus; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(&no_bus_cmd, "DBUS_SESSION_BUS_ADDRESS"),
            Some(None),
            "substrate child must not inherit the host D-Bus without a private replacement; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(&no_bus_cmd, "AT_SPI_BUS_ADDRESS"),
            Some(None),
            "substrate child without a private D-Bus must remove the host AT-SPI bus; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(no_bus_tokio_cmd.as_std(), "DBUS_SESSION_BUS_ADDRESS"),
            Some(None),
            "tokio substrate child must not inherit the host D-Bus without a private replacement; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env(no_bus_tokio_cmd.as_std(), "AT_SPI_BUS_ADDRESS"),
            Some(None),
            "tokio substrate child without a private D-Bus must remove the host AT-SPI bus; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            explicit_env_value(&no_bus_cmd, "XDG_RUNTIME_DIR").as_deref(),
            Some("/tmp/ah-runtime-no-bus")
        );
        assert_eq!(
            explicit_env_value(no_bus_tokio_cmd.as_std(), "XDG_RUNTIME_DIR").as_deref(),
            Some("/tmp/ah-runtime-no-bus")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_find_new_wayland_socket_detects_replaced_stale_socket() {
        let log_path = test_log_path("test_find_new_wayland_socket_detects_replaced_stale_socket");
        let existing = vec![wayland_socket("wayland-1", 1, 10)];
        let current = vec![wayland_socket("wayland-1", 1, 99)];
        let result = find_new_or_replaced_wayland_socket(&existing, &current);
        std::fs::write(&log_path, format!("result={result:?}\n")).expect("write log");
        assert_eq!(result.as_deref(), Some("wayland-1"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
