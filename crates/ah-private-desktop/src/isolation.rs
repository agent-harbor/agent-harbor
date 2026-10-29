// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Re-execution of the current program without the operator's desktop.

use std::path::Path;

/// Variables that would point a child at the operator's own desktop. A
/// program that only ever talks to the private sessions it starts must pass
/// none of them on.
pub const DESKTOP_ENV: &[&str] = &[
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "SWAYSOCK",
    "I3SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "AT_SPI_BUS_ADDRESS",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "DESKTOP_SESSION",
];

/// Whether this process is already the isolated re-execution that
/// [`reexec_isolated`] started with `marker`.
pub fn is_isolated(marker: &str) -> bool {
    std::env::var_os(marker).is_some()
}

/// Re-execute this program, with the same arguments, without the operator's
/// desktop variables ([`DESKTOP_ENV`]), with a fixture `HOME` and XDG base
/// directories and a private `XDG_RUNTIME_DIR` (both under `work_dir`), and
/// with `marker=1` set. Returns `Ok(())` at once in the re-executed process
/// (where `marker` is set) and on platforms without `exec`; otherwise it
/// returns only on failure.
///
/// `XDG_RUNTIME_DIR` is replaced rather than kept: with no
/// `DBUS_SESSION_BUS_ADDRESS`, D-Bus clients (GLib's GDBus, sd-bus, zbus) fall
/// back to `$XDG_RUNTIME_DIR/bus`, the operator's session bus on a systemd
/// host (the user-bus convention of `sd_bus_open_user(3)`,
/// <https://www.freedesktop.org/software/systemd/man/latest/sd_bus_open_user.html>).
pub fn reexec_isolated(marker: &str, work_dir: &Path) -> std::io::Result<()> {
    if is_isolated(marker) {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        let home = work_dir.join("home");
        let runtime = work_dir.join("runtime");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&runtime)?;
        // The XDG Base Directory spec requires the runtime directory to be
        // owned by the user with mode 0700.
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))?;
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.args(std::env::args_os().skip(1));
        for key in DESKTOP_ENV {
            command.env_remove(key);
        }
        command
            .env(marker, "1")
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_STATE_HOME", home.join(".local/state"));
        Err(command.exec())
    }
    #[cfg(not(unix))]
    {
        let _ = work_dir;
        Ok(())
    }
}
