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
use std::io::IsTerminal;
#[cfg(target_os = "linux")]
use std::process::{Child, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use tracing::debug;

/// Set on the children of a session that runs on Agent Harbor's nested
/// compositor, naming its `WAYLAND_DISPLAY` socket: the marker
/// [`DisplaySession::require_operator_display_from`] uses to refuse a display
/// nobody watches.
#[cfg(target_os = "linux")]
pub(crate) const NESTED_WAYLAND_DISPLAY_ENV: &str = "AH_NESTED_WAYLAND_DISPLAY";

/// Whether a `WAYLAND_DISPLAY` socket is one of Agent Harbor's own headless
/// compositors by its name: the weston socket [`DisplaySession::ensure`]
/// names `ah-<pid>-<n>-wl`, or a socket inside the private
/// `ah-desktop-<random>` runtime directory of an `ah desktop` session's
/// headless sway (`LinuxSubstrate`, whose children see the socket's
/// absolute path). The sway [`DisplaySession::ensure`] starts picks
/// `wayland-<n>`, which only [`NESTED_WAYLAND_DISPLAY_ENV`] identifies.
#[cfg(target_os = "linux")]
fn is_agent_harbor_nested_socket(socket: &str) -> bool {
    let path = std::path::Path::new(socket);
    let in_desktop_runtime = path
        .parent()
        .and_then(|dir| dir.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|dir| dir.starts_with("ah-desktop-"));
    if in_desktop_runtime {
        return true;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(socket);
    let Some(rest) = name.strip_prefix("ah-") else {
        return false;
    };
    let rest = rest.strip_suffix("-wl").unwrap_or(rest);
    let mut parts = rest.split('-');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(pid), Some(n), None)
            if !pid.is_empty() && !n.is_empty()
                && pid.bytes().all(|b| b.is_ascii_digit())
                && n.bytes().all(|b| b.is_ascii_digit())
    )
}

/// Counter for generating unique compositor socket names.
#[cfg(target_os = "linux")]
static COMPOSITOR_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinuxLoginSurface {
    LocalDesktop,
    RemoteView,
}

/// Runtime inputs for deciding whether the login browser can be surfaced as a
/// real top-level window on the user's Linux desktop.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinuxLocalDesktopDetector {
    pub(crate) ah_server_local: bool,
    pub(crate) display_present: bool,
    pub(crate) headless: bool,
}

#[cfg(target_os = "linux")]
impl LinuxLocalDesktopDetector {
    pub(crate) fn detect() -> Self {
        Self {
            ah_server_local: ![
                "AH_REMOTE_SERVER",
                "AH_REST_BASE_URL",
                "AH_REMOTE_COMMAND_EXEC_SOCKET",
            ]
            .into_iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty())),
            display_present: std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var_os("DISPLAY").is_some(),
            // No controlling terminal means there is no local interactive shell
            // to coordinate with a top-level browser window, so keep using the
            // remote-view handoff even if a display is technically present.
            headless: !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()),
        }
    }

    pub(crate) fn usable_local_desktop(self) -> bool {
        self.ah_server_local && self.display_present && !self.headless
    }

    pub(crate) fn login_surface(self) -> LinuxLoginSurface {
        if self.usable_local_desktop() {
            LinuxLoginSurface::LocalDesktop
        } else {
            LinuxLoginSurface::RemoteView
        }
    }
}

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
    /// The bundled sway config, retained so runtime config reloads keep working.
    #[cfg(target_os = "linux")]
    sway_config: Option<crate::headless_sway::MaterializedSwayConfig>,
    /// The WAYLAND_DISPLAY socket name to set on child processes.
    #[cfg(target_os = "linux")]
    wayland_display: Option<String>,
    /// Whether `wayland_display` is Agent Harbor's nested compositor (one
    /// this process started, or inherited through
    /// [`NESTED_WAYLAND_DISPLAY_ENV`]); children are told so, and
    /// [`DisplaySession::require_operator_display_from`] refuses it.
    #[cfg(target_os = "linux")]
    nested: bool,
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

    /// The display the operator is looking at, for a window they must see
    /// (the forwarding-setup window; `specs/Email-Login-Link-Forwarding.md`
    /// § 4, "Launch and transport"). Unlike [`Self::ensure`] this NEVER starts
    /// the nested compositor: a window on a display nobody watches is a hidden
    /// window. `Err` carries the reason (`no-visible-display`).
    ///
    /// On Linux it needs `WAYLAND_DISPLAY` or `DISPLAY`, and refuses a
    /// `WAYLAND_DISPLAY` that is Agent Harbor's own nested compositor (named by
    /// [`NESTED_WAYLAND_DISPLAY_ENV`], a weston socket `ah-<pid>-<n>-wl`, or a
    /// socket in an `ah desktop` session's `ah-desktop-*` runtime directory;
    /// see [`Self::ensure`]) when no X display is present either. macOS and
    /// Windows always have the native display.
    ///
    /// `env` looks up an environment variable (`std::env::var` in production;
    /// injected by tests).
    // The `return` in the linux cfg block is required: the non-linux block is a
    // separate arm, so clippy's needless_return is a false positive here.
    #[allow(clippy::needless_return)]
    pub(crate) fn require_operator_display_from(
        env: &dyn Fn(&str) -> Option<String>,
    ) -> std::result::Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            let wayland = env("WAYLAND_DISPLAY").filter(|v| !v.trim().is_empty());
            let x11 = env("DISPLAY").filter(|v| !v.trim().is_empty());
            let marker = env(NESTED_WAYLAND_DISPLAY_ENV).filter(|v| !v.trim().is_empty());
            let wayland_is_ours = wayland.as_deref().is_some_and(|socket| {
                is_agent_harbor_nested_socket(socket) || marker.as_deref() == Some(socket)
            });
            return match (wayland, x11) {
                (None, None) => Err(
                    "neither WAYLAND_DISPLAY nor DISPLAY is set; run setup from \
                     a desktop session the operator can see"
                        .to_string(),
                ),
                (Some(_), None) if wayland_is_ours => Err(
                    "WAYLAND_DISPLAY is Agent Harbor's own nested compositor, which nobody \
                     watches; run setup from the operator's desktop session"
                        .to_string(),
                ),
                (wayland, _) => Ok(Self {
                    compositor: None,
                    sway_config: None,
                    // Prefer X11 when the Wayland socket is our nested one.
                    wayland_display: wayland.filter(|_| !wayland_is_ours),
                    nested: false,
                }),
            };
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = env;
            Ok(Self {})
        }
    }

    /// A display for a hermetic setup test: the test runner's display (Xvfb
    /// under the `just test-*` recipes) or, on a host with none, the nested
    /// compositor [`Self::ensure`] starts. Never for a production target.
    pub(crate) fn for_hermetic_setup() -> Result<Self> {
        Self::ensure()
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
                let mut overrides = vec![
                    ("WAYLAND_DISPLAY", Some(socket.clone())),
                    ("XDG_SESSION_TYPE", Some("wayland".to_string())),
                    ("DISPLAY", None),
                ];
                if self.nested {
                    overrides.push((NESTED_WAYLAND_DISPLAY_ENV, Some(socket.clone())));
                }
                return overrides;
            }
        }
        Vec::new()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn for_test_wayland(socket: impl Into<String>) -> Self {
        Self {
            compositor: None,
            sway_config: None,
            wayland_display: Some(socket.into()),
            nested: false,
        }
    }

    /// Build a lightweight child-env view that reuses the same display socket
    /// without taking ownership of the compositor process.
    #[cfg(target_os = "linux")]
    pub(crate) fn detached_child_env(&self) -> Self {
        Self {
            compositor: None,
            sway_config: None,
            wayland_display: self.wayland_display.clone(),
            nested: self.nested,
        }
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

    /// Chromium command-line flags appropriate for the detected display and
    /// rendering environment.
    ///
    /// On headless hosts (where we launched a nested compositor) or hosts
    /// without a usable GPU (no DRM render node under `/dev/dri/renderD*`),
    /// Chromium's hardware-GPU probing can hang during startup on those hosts.
    /// These flags force software rendering while retaining Chromium's sandbox,
    /// which is required for user-facing login and browser-profile windows.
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
                // hardware GPU (see STEALTH_INIT_SCRIPT). Keep Chromium sandboxed:
                // software rendering is not a valid reason to disable the renderer
                // sandbox for untrusted login/OAuth pages.
                flags.push("--use-gl=angle".to_string());
                flags.push("--use-angle=swiftshader".to_string());
                flags.push("--enable-unsafe-swiftshader".to_string());
                flags.push("--disable-dev-shm-usage".to_string());
            }
            // When we launched a nested Wayland compositor, point Chromium at it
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

    /// Electron automation-host flags for a nested/headless display.
    ///
    /// Electron can hang before `app.whenReady()` when its zygote starts inside
    /// the nested automation compositor. Chromium requires `--no-sandbox`
    /// whenever `--no-zygote` is used, so this narrowly scoped launcher receives
    /// the pair. User-facing Chromium callers must use [`Self::chromium_flags`]
    /// and therefore retain the sandbox for untrusted login pages.
    // The `return` inside the linux cfg block is required: the `#[cfg(not(linux))]`
    // block below is a separate arm, so this is not a tail expression on Linux —
    // clippy's needless_return is a false positive under the cfg split.
    #[allow(clippy::needless_return)]
    pub(crate) fn electron_automation_flags(&self) -> Vec<String> {
        #[cfg(target_os = "linux")]
        {
            return self
                .electron_automation_flags_for_environment(self.is_nested() || !has_usable_gpu());
        }

        #[cfg(not(target_os = "linux"))]
        {
            self.chromium_flags()
        }
    }

    #[cfg(target_os = "linux")]
    fn electron_automation_flags_for_environment(&self, needs_zygote_bypass: bool) -> Vec<String> {
        let mut flags = self.chromium_flags();
        if needs_zygote_bypass {
            flags.push("--no-zygote".to_string());
            flags.push("--no-sandbox".to_string());
        }
        flags
    }

    #[cfg(target_os = "linux")]
    fn ensure_linux() -> Result<Self> {
        // If a display server is already available, use it directly.
        if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            debug!("Display server already available, no compositor needed");
            // Propagate an existing WAYLAND_DISPLAY into the session so downstream
            // flag logic targets the right compositor: `chromium_flags()` adds
            // `--ozone-platform=wayland` (without it Electron/Chromium default to
            // X11 and die with "Missing X server or $DISPLAY" on a headless host),
            // and `env_overrides()` re-exports it to child processes. An X11-only
            // ($DISPLAY, no WAYLAND_DISPLAY) session leaves this None.
            let wayland_display =
                std::env::var("WAYLAND_DISPLAY").ok().filter(|value| !value.is_empty());
            // Running inside a nested session Agent Harbor started: keep the
            // marker so grandchildren know too.
            let nested = wayland_display.is_some()
                && std::env::var(NESTED_WAYLAND_DISPLAY_ENV).ok() == wayland_display;
            return Ok(Self {
                compositor: None,
                sway_config: None,
                wayland_display,
                nested,
            });
        }

        debug!("No display server found, launching nested Wayland compositor");

        // A host without a display needs a compositor, and the agent-harbor
        // package only recommends sway (specs/Packaging.md § System
        // Dependencies): say so by name before trying to launch one
        // (BPP-M2p; `ah health`'s automation-host check reads the same
        // function).
        if let Some(problem) = ah_core::automation_host::display_problem() {
            anyhow::bail!("{problem}");
        }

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
        let (compositor, socket_name, sway_config) =
            Self::try_launch_sway(&runtime_dir, &session_id)
                .map(|(child, socket, config)| (child, socket, Some(config)))
                .or_else(|e| {
                    debug!(error = %e, "Sway not available, trying weston");
                    let weston_socket = format!("{}-wl", session_id);
                    Self::try_launch_weston(&runtime_dir, &weston_socket)
                        .map(|child| (child, weston_socket, None))
                })
                .with_context(|| {
                    "Failed to launch a Wayland compositor for headless automation.\n\n\
                     Install sway or weston, or run from within a desktop session.\n\
                     In a nix devshell, these are already available."
                })?;

        // Wait for the compositor to create its socket
        let socket_path = std::path::Path::new(&runtime_dir).join(&socket_name);
        let session = Self {
            compositor: Some(compositor),
            sway_config,
            wayland_display: Some(socket_name.clone()),
            nested: true,
        };
        Self::wait_for_socket(&socket_path)?;

        debug!(
            socket = %socket_name,
            "Nested Wayland compositor ready"
        );

        Ok(session)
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
    fn try_launch_sway(
        runtime_dir: &str,
        session_id: &str,
    ) -> Result<(Child, String, crate::headless_sway::MaterializedSwayConfig)> {
        let sway_config =
            crate::headless_sway::materialize_sway_config(std::path::Path::new(runtime_dir))?;

        // Snapshot the *live* wayland-* sockets before launch. We deliberately
        // ignore dead leftover sockets: sway auto-assigns the lowest free
        // `wayland-N` name and will reuse the name of a crashed/leaked
        // predecessor (libwayland only skips names whose lock a live process
        // still holds). If we snapshotted such a stale name as "existing", the
        // set-difference below would never see sway's reused name appear and we
        // would wrongly fall back to weston — which wayvnc cannot attach to.
        let existing_sockets = Self::list_live_wayland_sockets(runtime_dir);

        let mut cmd = Command::new("sway");
        cmd.env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("XDG_RUNTIME_DIR", runtime_dir)
            // Use a unique IPC socket so multiple sway instances don't collide
            .env("SWAYSOCK", format!("{}/{}-ipc", runtime_dir, session_id))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        cmd.arg("-c").arg(sway_config.path());

        let mut child = cmd.spawn().context("Failed to spawn sway")?;

        debug!(
            pid = child.id(),
            "Launched sway (headless), detecting socket..."
        );

        // Wait for sway to publish its wayland-N socket. If detection fails we
        // must reap the sway we just spawned: a std `Child` does NOT kill the
        // process on drop, so returning `Err` here would otherwise leak an
        // orphan compositor. That orphan keeps its `wayland-N` socket bound,
        // which is exactly what makes the *next* launch misdetect and fall back
        // to weston — so failing to clean it up turns a one-off failure into a
        // persistent one.
        let socket_name = match Self::detect_new_wayland_socket(runtime_dir, &existing_sockets) {
            Ok(name) => name,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };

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

        Ok((child, socket_name, sway_config))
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

    /// Whether a `wayland-*` display socket currently has a live compositor
    /// accepting clients.
    ///
    /// A leftover socket *file* from a crashed or leaked compositor still exists
    /// on disk but refuses connections, so a filename-only check cannot tell a
    /// live display from a dead one. Probing with a real `connect()` does: a
    /// success means some compositor is listening. (The connection is dropped
    /// immediately; a client connect+disconnect is harmless to the compositor.)
    #[cfg(target_os = "linux")]
    fn wayland_socket_is_live(runtime_dir: &str, name: &str) -> bool {
        let path = std::path::Path::new(runtime_dir).join(name);
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }

    /// List `wayland-*` display sockets that currently have a live compositor
    /// listening. Dead leftover sockets are excluded so they can never mask a
    /// freshly launched compositor that happens to reuse their name.
    #[cfg(target_os = "linux")]
    fn list_live_wayland_sockets(runtime_dir: &str) -> Vec<String> {
        Self::list_wayland_sockets(runtime_dir)
            .into_iter()
            .filter(|name| Self::wayland_socket_is_live(runtime_dir, name))
            .collect()
    }

    /// Wait for a wayland-N socket with a *live* compositor to appear that
    /// wasn't in `existing` (which is itself a live-only snapshot). Requiring
    /// liveness — rather than mere file presence — is what lets us correctly
    /// detect sway rebinding the name of a dead predecessor: the stale socket
    /// file is present the whole time but only starts accepting connections once
    /// sway has finished binding it.
    #[cfg(target_os = "linux")]
    fn detect_new_wayland_socket(runtime_dir: &str, existing: &[String]) -> Result<String> {
        // Wait up to 45s: under load (e.g. a remote-view session also starting a
        // browser + VNC server) headless sway with the pixman software renderer
        // can take 15–20s to publish its socket. Falling back to weston here would
        // break wayvnc, which only works with wlroots compositors — so prefer to
        // wait for sway.
        for _ in 0..450 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let current = Self::list_wayland_sockets(runtime_dir);
            for socket in &current {
                if !existing.contains(socket) && Self::wayland_socket_is_live(runtime_dir, socket) {
                    return Ok(socket.clone());
                }
            }
        }

        // Fallback: if detection failed, try wayland-0 — but only if a live
        // compositor is actually listening on it, never a stale socket file.
        let fallback = "wayland-0".to_string();
        if Self::wayland_socket_is_live(runtime_dir, &fallback) {
            debug!("Socket detection failed, falling back to wayland-0");
            return Ok(fallback);
        }

        anyhow::bail!(
            "Sway did not create a Wayland socket in {} within 45 seconds",
            runtime_dir
        );
    }

    #[cfg(target_os = "linux")]
    fn wait_for_socket(socket_path: &std::path::Path) -> Result<()> {
        // Poll for the socket to appear (up to 45 seconds — see the note in
        // detect_new_wayland_socket about slow startup under load).
        for _ in 0..450 {
            if socket_path.exists() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        anyhow::bail!(
            "Wayland compositor did not create socket at {} within 45 seconds",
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
        {
            if let Some(ref mut compositor) = self.compositor {
                debug!("Shutting down nested Wayland compositor");
                let _ = compositor.kill();
                let _ = compositor.wait();
            }
            self.sway_config.take();
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::DisplaySession;
    #[cfg(target_os = "linux")]
    use super::{LinuxLocalDesktopDetector, LinuxLoginSurface};

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn local_desktop_detector_matrix_linux() {
        for ah_server_local in [false, true] {
            for display_present in [false, true] {
                for headless in [false, true] {
                    let detector = LinuxLocalDesktopDetector {
                        ah_server_local,
                        display_present,
                        headless,
                    };
                    let expected = ah_server_local && display_present && !headless;
                    assert_eq!(
                        detector.usable_local_desktop(),
                        expected,
                        "local={ah_server_local} display={display_present} headless={headless}"
                    );
                    assert_eq!(
                        detector.login_surface(),
                        if expected {
                            LinuxLoginSurface::LocalDesktop
                        } else {
                            LinuxLoginSurface::RemoteView
                        },
                        "surface local={ah_server_local} display={display_present} headless={headless}"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn chromium_flags_keep_user_facing_browser_sandboxed() {
        let session = DisplaySession::for_test_wayland("wayland-test-9");
        let flags = session.chromium_flags();
        assert!(
            !flags.iter().any(|flag| flag == "--no-zygote" || flag == "--no-sandbox"),
            "user-facing Chromium must keep its sandbox even on a nested display: {flags:?}"
        );
        assert!(flags.iter().any(|flag| flag == "--ozone-platform=wayland"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn electron_automation_flags_pair_no_zygote_with_no_sandbox() {
        let session = DisplaySession::for_test_wayland("wayland-test-10");
        let flags = session.electron_automation_flags_for_environment(true);
        assert!(flags.iter().any(|flag| flag == "--no-zygote"));
        assert!(flags.iter().any(|flag| flag == "--no-sandbox"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn detached_child_env_reuses_socket_without_owning_compositor() {
        let session = DisplaySession::for_test_wayland("wayland-test-11");
        let detached = session.detached_child_env();

        assert_eq!(detached.env_overrides(), session.env_overrides());
        assert!(!detached.is_nested());
    }
}
