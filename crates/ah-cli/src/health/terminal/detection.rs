// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal environment detection with version information

use crate::health::types::{ShellInfo, TerminalEnvironmentInfo};
use ah_mux::{ScreenMultiplexer, TmuxMultiplexer};
use std::env;
#[cfg(unix)]
use std::path::Path;

#[cfg(target_os = "linux")]
use std::fs;

#[cfg(all(unix, not(target_os = "linux")))]
use std::process::Command;

/// Get terminal environments with version information
pub fn get_terminal_environments_with_versions() -> Vec<TerminalEnvironmentInfo> {
    use ah_mux::detection::detect_terminal_environments;

    detect_terminal_environments()
        .iter()
        .map(|env| {
            let name = env.display_name().to_string();
            let version = get_terminal_version(env);
            TerminalEnvironmentInfo::new(name, version)
        })
        .collect()
}

/// Attempt to detect the current user's shell.
///
/// The detector prefers inspecting the parent process tree to find a known shell.
/// If that fails (or isn't available on the platform), it falls back to standard
/// environment variables such as `SHELL` and `COMSPEC`.
pub fn detect_current_shell() -> Option<ShellInfo> {
    detect_shell_from_process_tree().or_else(detect_shell_from_env)
}

/// Known shell executable names (lowercase, without path).
/// Only consumed by the unix `detect_shell_from_process_tree` implementations
/// (Linux reads `/proc/{pid}/comm`; other-unix shells out to `ps`). The
/// Windows implementation just returns `None`.
#[cfg(unix)]
const KNOWN_SHELLS: &[&str] = &[
    "bash",
    "zsh",
    "fish",
    "sh",
    "dash",
    "ksh",
    "tcsh",
    "csh",
    "pwsh",
    "powershell",
    "cmd.exe",
    "cmd",
    "nushell",
    "nu",
    "xonsh",
    "elvish",
];

#[cfg(target_os = "linux")]
fn detect_shell_from_process_tree() -> Option<ShellInfo> {
    let mut pid = std::process::id();
    // Walk a few hops up the process tree to find a known shell parent
    for _ in 0..6 {
        let parent_pid = read_parent_pid(pid)?;
        if parent_pid <= 1 {
            break;
        }

        if let Some((name, path)) = read_process_command(parent_pid) {
            if is_known_shell(&name) {
                let path_string = path.map(|p| p.to_string_lossy().to_string());
                return Some(ShellInfo::new(
                    name,
                    path_string,
                    format!("process:{parent_pid}"),
                ));
            }
        }

        pid = parent_pid;
    }

    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn detect_shell_from_process_tree() -> Option<ShellInfo> {
    let parent_pid = unsafe { libc::getppid() as u32 };
    if parent_pid == 0 {
        return None;
    }

    if let Some(name) = read_command_via_ps(parent_pid) {
        if is_known_shell(&name) {
            return Some(ShellInfo::new(name, None, format!("process:{parent_pid}")));
        }
    }

    None
}

#[cfg(windows)]
fn detect_shell_from_process_tree() -> Option<ShellInfo> {
    None
}

fn detect_shell_from_env() -> Option<ShellInfo> {
    if let Ok(shell) = env::var("SHELL") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() {
            return Some(ShellInfo::from_path(trimmed.to_string(), "env:SHELL"));
        }
    }

    if let Ok(comspec) = env::var("COMSPEC") {
        let trimmed = comspec.trim();
        if !trimmed.is_empty() {
            return Some(ShellInfo::from_path(trimmed.to_string(), "env:COMSPEC"));
        }
    }

    None
}

#[cfg(target_os = "linux")]
fn read_parent_pid(pid: u32) -> Option<u32> {
    let status_path = format!("/proc/{pid}/status");
    let status_content = fs::read_to_string(status_path).ok()?;
    for line in status_content.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_process_command(pid: u32) -> Option<(String, Option<std::path::PathBuf>)> {
    let exe_path = fs::read_link(format!("/proc/{pid}/exe")).ok();
    let name_from_exe = exe_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|name| name.to_str())
        .map(|name| name.to_string());

    let name_from_comm = fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|content| content.trim().to_string());

    let name = name_from_exe.or(name_from_comm)?;
    Some((name, exe_path))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_command_via_ps(pid: u32) -> Option<String> {
    use ah_process_output::ReliableOutput;
    let output = Command::new("ps")
        .arg("-p")
        .arg(pid.to_string())
        .arg("-o")
        .arg("comm=")
        .reliable_output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let command = String::from_utf8_lossy(&output.stdout);
    let trimmed = command.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(unix)]
fn is_known_shell(raw_name: &str) -> bool {
    let base_name = Path::new(raw_name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(raw_name)
        .to_ascii_lowercase();

    KNOWN_SHELLS.iter().any(|known| *known == base_name)
}

/// Get version for a specific terminal environment using the multiplexer's version() method
fn get_terminal_version(env: &ah_mux::detection::TerminalEnvironment) -> Option<String> {
    use ah_mux::detection::{TerminalEmulator, TerminalEnvironment, TerminalMultiplexer};
    use ah_mux_core::Multiplexer;

    match env {
        // True multiplexers
        TerminalEnvironment::Multiplexer(TerminalMultiplexer::Tmux) => {
            TmuxMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Multiplexer(TerminalMultiplexer::Zellij) => {
            ah_mux::ZellijMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Multiplexer(TerminalMultiplexer::Screen) => {
            ScreenMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }

        // Terminal emulators
        TerminalEnvironment::Emulator(TerminalEmulator::Kitty) => {
            let mux = ah_mux::KittyMultiplexer::default();
            Multiplexer::version(&mux)
        }
        TerminalEnvironment::Emulator(TerminalEmulator::Ghostty) => {
            ah_mux::GhosttyMultiplexer::new()
                .ok()
                .and_then(|mux| Multiplexer::version(&mux))
        }

        #[cfg(target_os = "linux")]
        TerminalEnvironment::Emulator(TerminalEmulator::Tilix) => {
            ah_mux::TilixMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        #[cfg(not(target_os = "linux"))]
        TerminalEnvironment::Emulator(TerminalEmulator::Tilix) => None,

        TerminalEnvironment::Emulator(TerminalEmulator::WezTerm) => {
            ah_mux::WezTermMultiplexer::new()
                .ok()
                .and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emulator(TerminalEmulator::Neovim) => {
            ah_mux::NeovimMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emulator(TerminalEmulator::Vim) => {
            ah_mux::VimMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emulator(TerminalEmulator::Emacs) => {
            ah_mux::EmacsMultiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emulator(TerminalEmulator::ITerm2) => {
            ah_mux::ITerm2Multiplexer::new().ok().and_then(|mux| Multiplexer::version(&mux))
        }
        TerminalEnvironment::Emulator(TerminalEmulator::WindowsTerminal) => {
            ah_mux::WindowsTerminalMultiplexer::new()
                .ok()
                .and_then(|mux| Multiplexer::version(&mux))
        }
    }
}
