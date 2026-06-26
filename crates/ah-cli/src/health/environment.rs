// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Environment capability detection for `ah health`.
//!
//! Surfaces the display + GPU characteristics that determine how browser and
//! desktop automation run on this host: whether a usable GPU is present,
//! whether a display server exists or a nested headless compositor must be
//! launched, and the resulting Electron/Chromium render mode. On GPU-less /
//! headless hosts these are the signals that drive the software-rendering
//! launch flags (see `crate::display_session::DisplaySession::chromium_flags`),
//! so reporting them here makes the automation behaviour transparent.

use serde::Serialize;
use std::fmt::Write as _;

/// Detected display + GPU capabilities relevant to browser/desktop automation.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct EnvironmentCapabilities {
    /// `"wayland"`, `"x11"`, or `"headless"` (no display server in this session).
    pub display_server: String,
    /// Whether a DRM render node (`/dev/dri/renderD*`) is present.
    pub gpu_render_node: bool,
    /// `"hardware"` or `"software"` — how Electron/Chromium will render.
    pub render_mode: String,
    /// Name of the nested compositor that would be used for headless operation,
    /// if one is available on PATH.
    pub nested_compositor: Option<String>,
    /// Whether `XDG_RUNTIME_DIR` is set and points at an existing directory.
    pub xdg_runtime_dir: bool,
    /// Whether browser automation can run on this host (a display path exists:
    /// either a live display server, or a nested compositor we can launch).
    pub browser_automation_ready: bool,
}

/// Detect the current host's display/GPU capabilities.
pub(crate) fn collect() -> EnvironmentCapabilities {
    let display_server = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "x11"
    } else {
        "headless"
    }
    .to_string();

    let gpu_render_node = gpu_render_node_present();
    let render_mode = if gpu_render_node {
        "hardware"
    } else {
        "software"
    }
    .to_string();

    let nested_compositor = ["sway", "weston", "cage"]
        .into_iter()
        .find(|bin| binary_on_path(bin))
        .map(|s| s.to_string());

    let xdg_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| std::path::Path::new(&d).is_dir())
        .unwrap_or(false);

    // Automation needs either a live display server, or the ability to launch a
    // nested headless compositor. (Rendering itself falls back to software when
    // there is no GPU, which is handled at launch time.)
    let browser_automation_ready = display_server != "headless" || nested_compositor.is_some();

    EnvironmentCapabilities {
        display_server,
        gpu_render_node,
        render_mode,
        nested_compositor,
        xdg_runtime_dir,
        browser_automation_ready,
    }
}

/// Whether a usable GPU render node is present. On non-Linux the native window
/// system is always available, so we report a hardware path.
fn gpu_render_node_present() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::display_session::has_usable_gpu()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Whether `name` is found in any directory on `PATH`.
fn binary_on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).exists()))
        .unwrap_or(false)
}

/// Render the capabilities as a human-readable block for `ah health`.
pub(crate) fn format_human(caps: &EnvironmentCapabilities) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "\nEnvironment Capabilities:");
    let _ = writeln!(s, "  Display server:        {}", caps.display_server);
    let _ = writeln!(
        s,
        "  GPU render node:       {}",
        if caps.gpu_render_node {
            "present"
        } else {
            "absent (no /dev/dri/renderD*)"
        }
    );
    let _ = writeln!(
        s,
        "  Electron render mode:  {}",
        if caps.render_mode == "software" {
            "software (GPU disabled, --no-zygote)"
        } else {
            "hardware-accelerated"
        }
    );
    let _ = writeln!(
        s,
        "  Headless compositor:   {}",
        caps.nested_compositor.as_deref().unwrap_or("none (install sway/weston)")
    );
    let _ = writeln!(
        s,
        "  XDG_RUNTIME_DIR:       {}",
        if caps.xdg_runtime_dir {
            "ok"
        } else {
            "missing (fallback used)"
        }
    );
    let _ = writeln!(
        s,
        "  Browser automation:    {}",
        if caps.browser_automation_ready {
            "ready"
        } else {
            "unavailable (no display path)"
        }
    );
    s
}
