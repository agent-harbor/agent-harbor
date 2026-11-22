// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the Windows half of the isolated environment of an
//! `env_clear`ed `ah session import` (or `ah session-file audit`) child.
//!
//! Unix resolves every store from `HOME` and `XDG_*`. Windows resolves the
//! native agent store home from `USERPROFILE`
//! (`ah_core::user_home::resolve_native_agent_store_home`), and the per-user
//! directories from `APPDATA` and `LOCALAPPDATA`. With them cleared, the
//! child falls back to the profile's known folder, the developer's real one,
//! and reads (or, in a real run, uploads) their own stores:
//! `%APPDATA%\Block\goose`, `%LOCALAPPDATA%\opencode`, `~/.claude`,
//! `~/.codex`, and AntiGravity's `~/.gemini`, which follows `GEMINI_DIR`.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::Path;
use std::process::Command;

/// On Windows, point `command`'s profile (`USERPROFILE`, `APPDATA`,
/// `LOCALAPPDATA`, `GEMINI_DIR`) at `home`, and its temporary directory
/// (`TEMP`, `TMP`) at `tmpdir`. `SystemRoot` and `USERNAME` are passed on:
/// Windows sockets need the first (without it a connect fails with
/// `WSAEPROVIDERFAILEDINIT`), and the device identity an upload registers
/// with is derived from the second (`ah_device_id::os_user_id`). Nothing on
/// other platforms.
pub fn isolate_windows_profile(command: &mut Command, home: &Path, tmpdir: &Path) {
    if !cfg!(windows) {
        return;
    }
    command
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .env("GEMINI_DIR", home.join(".gemini"))
        .env("TEMP", tmpdir)
        .env("TMP", tmpdir);
    for inherited in ["SystemRoot", "USERNAME"] {
        if let Some(value) = std::env::var_os(inherited) {
            command.env(inherited, value);
        }
    }
}
