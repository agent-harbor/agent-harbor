// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Display session management for headless GUI automation.
//!
//! When Agent Harbor needs to run browser automations (via Electron) on a
//! machine without a visible desktop, it must provide a display server.
//! Rather than using Chromium's `--ozone-platform=headless` (which disables
//! real rendering and gets flagged by bot-detection systems like Cloudflare
//! Turnstile), we launch a **nested Wayland compositor** that provides a
//! fully-functional display environment.
//!
//! # Why not standalone Playwright/Chromium?
//!
//! Services like ChatGPT, Claude, and others use browser fingerprinting and
//! bot-detection (Cloudflare Turnstile, etc.) that reliably block standalone
//! Playwright Chromium instances. These checks detect:
//!
//! - The `navigator.webdriver` flag and automation-controlled features
//! - Headless rendering characteristics (missing GPU, unusual screen metrics)
//! - Chromium builds that differ from official releases
//!
//! Electron embeds a stock Chromium that presents as a regular desktop
//! application, avoiding these detection vectors. By running Electron inside
//! a nested compositor, we get both headless operation AND a browser that
//! passes bot-detection — without needing a physical display.
//!
//! # User intervention — remote display
//!
//! When user intervention is needed (expired login, CAPTCHA), the browser
//! viewport must be surfaced to the user. Since the agent's browser runs in
//! an isolated display session, windows cannot be moved across session
//! boundaries — a remote display protocol is required:
//!
//! - **CDP Screencast** (primary, cross-platform): Uses Chrome DevTools
//!   Protocol's `Page.startScreencast` to stream frames and
//!   `Input.dispatch*Event` to relay user interactions. Works at the browser
//!   level, no OS display manipulation needed.
//! - **VNC + noVNC** (fallback, full desktop): wayvnc attaches to sway's
//!   wlr-screencopy protocol and exposes the compositor over VNC. noVNC
//!   provides a browser-based client requiring no installation.
//!
//! # Platform strategy
//!
//! ## Linux — Nested Wayland compositors
//!
//! On Linux, sway (wlroots-based) provides isolated Wayland display
//! sessions. It runs headless using a software renderer, and Electron
//! connects via `WAYLAND_DISPLAY`. Sway is preferred over weston because
//! wayvnc only works with wlroots compositors, and sway supports virtual
//! output management and active render loops for video capture.
//!
//! ## Windows and macOS — Concurrent desktop sessions (future)
//!
//! On Windows and macOS, the native window system is always available, so
//! no nested compositor is needed for basic operation. For fully isolated
//! agent sessions (e.g., running multiple agents with separate browser
//! profiles), these platforms support **concurrent desktop sessions** via
//! fast user switching:
//!
//! - **Windows**: `CreateProcessAsUser` with a dedicated agent user account,
//!   or Windows Station/Desktop isolation APIs. For user intervention:
//!   RDP session shadowing (`mstsc /shadow`) or a VNC server in the agent's
//!   session.
//! - **macOS**: `launchctl asuser` or login window sessions via
//!   `CGSCreateLoginSession`. For user intervention: connect to the agent
//!   session's VNC server (built-in Screen Sharing) from the active session.
//!
//! On all platforms, **CDP Screencast is the primary intervention mechanism**
//! since it operates at the browser level and requires no OS-specific setup.

use anyhow::Result;
use std::process::Command;

#[cfg(target_os = "linux")]
use anyhow::Context;
#[cfg(target_os = "linux")]
use std::process::{Child, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use tracing::debug;

/// Counter for generating unique compositor socket names.
#[cfg(target_os = "linux")]
static COMPOSITOR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A managed display session that provides a Wayland display for GUI apps.
///
/// On Linux, when no display server is available, this launches a nested
/// Wayland compositor (sway or weston) and provides the socket name for
/// child processes. The compositor is automatically killed when dropped.
///
/// On other platforms, this is a no-op since the native display is always
/// available.
pub(crate) struct DisplaySession {
    /// The compositor child process (only on Linux when we launched one).
    #[cfg(target_os = "linux")]
    compositor: Option<Child>,
    /// The WAYLAND_DISPLAY socket name to set on child processes.
    #[cfg(target_os = "linux")]
    wayland_display: Option<String>,
}

impl DisplaySession {
    /// Ensure a display is available, launching a nested compositor if needed.
    ///
    /// On Linux, if neither `DISPLAY` nor `WAYLAND_DISPLAY` is set, this
    /// launches a headless sway compositor and returns a session that
    /// provides the socket name.
    ///
    /// On macOS/Windows, this always returns a no-op session since the
    /// native display system is available.
    pub(crate) fn ensure() -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Self::ensure_linux()
        }

        #[cfg(not(target_os = "linux"))]
        {
            Ok(Self {})
        }
    }

    /// Apply display session environment variables to a child [`Command`].
    ///
    /// If this session launched a nested compositor, this sets
    /// `WAYLAND_DISPLAY` and `XDG_SESSION_TYPE=wayland` on the command,
    /// and removes `DISPLAY` to ensure Wayland is used.
    pub(crate) fn apply_env(&self, _cmd: &mut Command) {
        for (key, val) in self.env_overrides() {
            match val {
                Some(v) => {
                    _cmd.env(key, v);
                }
                None => {
                    _cmd.env_remove(key);
                }
            }
        }
    }

    /// Environment overrides this session imposes on child processes:
    /// `(key, Some(value))` sets the variable, `(key, None)` unsets it. On
    /// headless Linux this points children at the nested compositor's Wayland
    /// socket. Exposed separately from [`apply_env`] so callers using a command
    /// type other than [`std::process::Command`] (e.g. `tokio::process::Command`)
    /// can apply the same overrides.
    pub(crate) fn env_overrides(&self) -> Vec<(&'static str, Option<String>)> {
        #[cfg(target_os = "linux")]
        {
            if let Some(ref socket) = self.wayland_display {
                return vec![
                    ("WAYLAND_DISPLAY", Some(socket.clone())),
                    ("XDG_SESSION_TYPE", Some("wayland".to_string())),
                    ("DISPLAY", None),
                ];
            }
        }
        Vec::new()
    }

    /// Check whether this session launched a nested compositor (vs. using
    /// an existing display).
    #[allow(dead_code)]
    pub(crate) fn is_nested(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.compositor.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Chromium/Electron command-line flags appropriate for the detected
    /// environment.
    ///
    /// On headless hosts (where we launched a nested compositor) or hosts
    /// without a usable GPU (no DRM render node under `/dev/dri/renderD*`),
    /// Electron's GPU process and Chromium zygote hang during startup, freezing
    /// the main thread *before* `app.whenReady()` resolves — so the automation
    /// RPC server never reports ready. These flags force software rendering and
    /// skip the zygote/sandbox so the host comes up. `--no-zygote` is the
    /// critical one. This matches the project's known-good NixOS CI arguments
    /// (see `electron-app/tests/fixtures/electron-app.fixture.ts`).
    ///
    /// Returns an empty list on a normal hardware-accelerated desktop, so we do
    /// not degrade rendering or weaken the sandbox when it is not necessary.
    pub(crate) fn chromium_flags(&self) -> Vec<String> {
        #[cfg(target_os = "linux")]
        {
            let mut flags = Vec::new();
            if self.is_nested() || !has_usable_gpu() {
                // Use SwiftShader software GL rather than `--disable-gpu`. Fully
                // disabling the GPU makes `canvas.getContext('webgl')` return null —
                // a real desktop Chrome always has WebGL, so an absent context is a
                // strong automation/headless tell that sites (notably Google's OAuth
                // "secure browsers" check) reject. SwiftShader provides a *working*
                // WebGL context purely in software, so it neither needs a real GPU
                // nor hangs on hardware-GPU probing (the reason `--disable-gpu` was
                // used); the adapter then spoofs the renderer string to a plausible
                // hardware GPU (see STEALTH_INIT_SCRIPT). `--no-zygote` remains the
                // critical headless-startup flag.
                flags.push("--use-gl=angle".to_string());
                flags.push("--use-angle=swiftshader".to_string());
                flags.push("--enable-unsafe-swiftshader".to_string());
                flags.push("--disable-dev-shm-usage".to_string());
                flags.push("--no-zygote".to_string());
                flags.push("--no-sandbox".to_string());
            }
            // When we launched a nested Wayland compositor, point Electron at it
            // deterministically rather than letting Chromium probe for X11.
            if self.wayland_display.is_some() {
                flags.push("--ozone-platform=wayland".to_string());
            }
            flags
        }
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
    }

    #[cfg(target_os = "linux")]
    fn ensure_linux() -> Result<Self> {
        // If a display server is already available, use it directly.
        if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            debug!("Display server already available, no compositor needed");
            return Ok(Self {
                compositor: None,
                wayland_display: None,
            });
        }

        debug!("No display server found, launching nested Wayland compositor");

        // Ensure XDG_RUNTIME_DIR exists (required for Wayland socket creation)
        let runtime_dir = Self::ensure_xdg_runtime_dir()?;

        // Generate a unique identifier for this session
        let counter = COMPOSITOR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("ah-{}-{}", std::process::id(), counter);

        // Prefer sway (wlroots-based) because wayvnc — the VNC server used
        // for user intervention — only works with wlroots compositors. Sway
        // also supports virtual output management and has an active render
        // loop required for video capture. Fall back to weston if sway is
        // not available.
        let (compositor, socket_name) = Self::try_launch_sway(&runtime_dir, &session_id)
            .or_else(|e| {
                debug!(error = %e, "Sway not available, trying weston");
                let weston_socket = format!("{}-wl", session_id);
                Self::try_launch_weston(&runtime_dir, &weston_socket)
                    .map(|child| (child, weston_socket))
            })
            .with_context(|| {
                "Failed to launch a Wayland compositor for headless automation.\n\n\
                     Install sway or weston, or run from within a desktop session.\n\
                     In a nix devshell, these are already available."
            })?;

        // Wait for the compositor to create its socket
        let socket_path = std::path::Path::new(&runtime_dir).join(&socket_name);
        Self::wait_for_socket(&socket_path)?;

        debug!(
            socket = %socket_name,
            "Nested Wayland compositor ready"
        );

        Ok(Self {
            compositor: Some(compositor),
            wayland_display: Some(socket_name),
        })
    }

    #[cfg(target_os = "linux")]
    fn ensure_xdg_runtime_dir() -> Result<String> {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            if std::path::Path::new(&dir).is_dir() {
                return Ok(dir);
            }
        }

        // Fallback: use /run/user/<uid> (standard systemd location)
        let uid = unsafe { libc::getuid() };
        let fallback = format!("/run/user/{}", uid);
        if std::path::Path::new(&fallback).is_dir() {
            return Ok(fallback);
        }

        anyhow::bail!(
            "XDG_RUNTIME_DIR is not set and /run/user/{uid} does not exist.\n\
             This directory is required for Wayland socket creation."
        );
    }

    /// Launch weston with a deterministic socket name.
    ///
    /// Weston supports `--socket=<name>` for explicit socket naming, making
    /// it straightforward to know the socket path in advance.
    #[cfg(target_os = "linux")]
    fn try_launch_weston(runtime_dir: &str, socket_name: &str) -> Result<Child> {
        let child = Command::new("weston")
            .arg("--backend=headless")
            .arg(format!("--socket={}", socket_name))
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to spawn weston")?;

        debug!(
            pid = child.id(),
            socket = socket_name,
            "Launched weston (headless)"
        );
        Ok(child)
    }

    /// Launch sway in headless mode and detect its auto-generated socket.
    ///
    /// Sway does not support `--socket` for the Wayland display socket —
    /// it auto-generates names like `wayland-0`, `wayland-1`, etc. We
    /// snapshot existing sockets before launch and detect the new one
    /// after sway starts (same approach as `wayland-run-test.sh`).
    #[cfg(target_os = "linux")]
    fn try_launch_sway(runtime_dir: &str, session_id: &str) -> Result<(Child, String)> {
        // Locate the sway config shipped with the project
        let sway_config = Self::find_sway_config();

        // Snapshot existing wayland-* sockets before launch
        let existing_sockets = Self::list_wayland_sockets(runtime_dir);

        let mut cmd = Command::new("sway");
        cmd.env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("XDG_RUNTIME_DIR", runtime_dir)
            // Use a unique IPC socket so multiple sway instances don't collide
            .env("SWAYSOCK", format!("{}/{}-ipc", runtime_dir, session_id))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(ref config_path) = sway_config {
            cmd.arg("-c").arg(config_path);
        }

        let child = cmd.spawn().context("Failed to spawn sway")?;

        debug!(
            pid = child.id(),
            "Launched sway (headless), detecting socket..."
        );

        // Wait for sway to create a new wayland-N socket (up to 5 seconds)
        let socket_name = Self::detect_new_wayland_socket(runtime_dir, &existing_sockets)?;

        debug!(socket = %socket_name, "Detected sway socket");

        // Tune server-side key auto-repeat for remote VNC use. The original
        // fast repeat (delay 200ms) caused duplicated characters: over a VNC
        // link the key-up event can arrive later than a short repeat delay, so
        // the compositor synthesizes spurious repeats (one keypress → many
        // characters). But disabling repeat entirely breaks hold-to-repeat —
        // noVNC forwards browser auto-repeat as repeated key-*down* events with
        // no intervening key-up, and wlroots only emits a character on the press
        // edge, so held keys never repeat without a server-side repeat timer. A
        // long delay (600ms) avoids latency-induced false repeats on a normal
        // press while still repeating when a key is genuinely held. Best-effort;
        // not fatal if it fails.
        Self::configure_key_repeat(&format!("{runtime_dir}/{session_id}-ipc"));

        Ok((child, socket_name))
    }

    /// Tune server-side keyboard auto-repeat on the nested sway compositor for
    /// remote VNC use (long delay so a normal press does not false-repeat under
    /// latency, but held keys still repeat). See the call site in
    /// [`Self::try_launch_sway`]. Best-effort; failures are logged, not fatal.
    #[cfg(target_os = "linux")]
    fn configure_key_repeat(swaysock: &str) {
        // sway requires separate `input … repeat_delay`/`repeat_rate` commands.
        for (setting, value) in [("repeat_delay", "600"), ("repeat_rate", "25")] {
            match Command::new("swaymsg")
                .env("SWAYSOCK", swaysock)
                .args(["input", "type:keyboard", setting, value])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    tracing::warn!(code = ?status.code(), %setting, %value, "swaymsg input returned non-zero");
                }
                Err(err) => {
                    tracing::warn!(%err, %setting, "Failed to run swaymsg to configure key repeat");
                }
            }
        }
        debug!("Configured server-side key repeat (delay 600ms, rate 25/s) on nested compositor");
    }

    /// Find the sway headless config shipped in the project's nix/ directory.
    #[cfg(target_os = "linux")]
    fn find_sway_config() -> Option<std::path::PathBuf> {
        // Try relative to the executable (works in dev and installed layouts)
        if let Ok(exe) = std::env::current_exe() {
            // Dev layout: target/debug/ah -> project_root/nix/sway-headless.conf
            for ancestor in exe.ancestors().skip(1) {
                let candidate = ancestor.join("nix/sway-headless.conf");
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
        // If not found, sway will use its default config (which may be fine)
        None
    }

    /// List existing wayland-* socket names in the runtime directory.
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

    /// Wait for a new wayland-N socket to appear that wasn't in `existing`.
    #[cfg(target_os = "linux")]
    fn detect_new_wayland_socket(runtime_dir: &str, existing: &[String]) -> Result<String> {
        // Wait up to 15s: under load (e.g. a remote-view session also starting a
        // browser + VNC server) headless sway can take several seconds to publish
        // its socket. Falling back to weston here would break wayvnc, which only
        // works with wlroots compositors — so prefer to wait for sway.
        for _ in 0..150 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let current = Self::list_wayland_sockets(runtime_dir);
            for socket in &current {
                if !existing.contains(socket) {
                    return Ok(socket.clone());
                }
            }
        }

        // Fallback: if detection failed, try wayland-0
        let fallback = "wayland-0".to_string();
        let fallback_path = std::path::Path::new(runtime_dir).join(&fallback);
        if fallback_path.exists() {
            debug!("Socket detection failed, falling back to wayland-0");
            return Ok(fallback);
        }

        anyhow::bail!(
            "Sway did not create a Wayland socket in {} within 15 seconds",
            runtime_dir
        );
    }

    #[cfg(target_os = "linux")]
    fn wait_for_socket(socket_path: &std::path::Path) -> Result<()> {
        // Poll for the socket to appear (up to 15 seconds — see the note in
        // detect_new_wayland_socket about slow startup under load).
        for _ in 0..150 {
            if socket_path.exists() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        anyhow::bail!(
            "Wayland compositor did not create socket at {} within 15 seconds",
            socket_path.display()
        );
    }
}

/// Whether the host exposes a usable GPU render node (`/dev/dri/renderD*`).
///
/// Absence means there is no hardware-accelerated rendering path available to
/// Chromium/Electron, so we must fall back to software rendering. Used both for
/// [`DisplaySession::chromium_flags`] and for capability reporting in
/// `ah health`.
#[cfg(target_os = "linux")]
pub(crate) fn has_usable_gpu() -> bool {
    std::fs::read_dir("/dev/dri")
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        })
        .unwrap_or(false)
}

impl Drop for DisplaySession {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(ref mut compositor) = self.compositor {
            debug!("Shutting down nested Wayland compositor");
            let _ = compositor.kill();
            let _ = compositor.wait();
        }
    }
}
