// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
//! Shell-aware command completion helpers for the TUI command palette.
//! The helpers here implement the "Approach 2" strategy from
//! `docs/research/TUI/command-paletter-suggestions-enhancement.md`:
//! detect the user's active shell and ask that shell for completion
//! candidates in a controlled, time-limited manner.

use ah_process_output::ReliableWaitWithOutput;
use std::path::Path;

#[cfg(target_os = "linux")]
use std::fs;
use std::process::{Command, Stdio};
use std::time::Duration;

use std::collections::HashSet;

use anyhow::{Context, Result};

/// Detected shell information (name + optional path).
#[derive(Clone, Debug)]
pub struct ShellInfo {
    pub name: String,
    pub path: Option<String>,
    pub detected_via: String,
}

impl ShellInfo {
    pub fn new(name: String, path: Option<String>, detected_via: String) -> Self {
        Self {
            name,
            path,
            detected_via,
        }
    }
}

/// Detect the current shell by inspecting the process tree, then falling back to environment
/// variables. The process-tree probe mirrors the `ah health` implementation to keep behavior
/// consistent between the CLI and TUI.
pub fn detect_shell() -> Option<ShellInfo> {
    detect_shell_from_process_tree().or_else(detect_shell_from_env)
}

/// Attempt to gather command candidates from the detected shell. This uses a safe-mode
/// initialization for each shell (no user rc files) and enforces a timeout to prevent slow or
/// hung shell startup from blocking the UI. On failure, an empty vector is returned so callers
/// can fall back to other sources.
pub fn collect_shell_commands(shell: &ShellInfo, timeout: Duration) -> Vec<String> {
    let name = shell.name.to_ascii_lowercase();
    let shell_bin = shell.path.clone().unwrap_or_else(|| shell.name.clone());

    let cmd_output = if name.contains("fish") {
        run_shell_command(&shell_bin, &["-c", "complete -C\"\""], timeout, None)
    } else if name.contains("zsh") {
        run_shell_command(
            &shell_bin,
            &[
                "-f",
                "-c",
                "emulate -L zsh -o no_aliases; autoload -Uz compinit; compinit -u -i; printf \"%s\\n\" ${(u)commands}",
            ],
            timeout,
            None,
        )
    } else if name.contains("bash") {
        run_shell_command(
            &shell_bin,
            &["--noprofile", "--norc", "-lc", "compgen -c"],
            timeout,
            None,
        )
    } else {
        Ok(String::new())
    };

    let Ok(raw) = cmd_output else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut commands = Vec::new();

    for line in raw.lines() {
        let trimmed = line.split('\t').next().unwrap_or(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            commands.push(trimmed.to_string());
        }
    }

    commands
}

/// A shell completion candidate with optional description.
#[derive(Clone, Debug)]
pub struct ShellCompletion {
    pub value: String,
    pub description: Option<String>,
}

/// Collect contextual completion candidates for the provided command line buffer.
/// Currently implemented for fish via `complete -C`, and returns an empty vector on failure.
pub fn collect_shell_contextual_completions(
    shell: &ShellInfo,
    line: &str,
    timeout: Duration,
) -> Vec<ShellCompletion> {
    let name = shell.name.to_ascii_lowercase();
    let shell_bin = shell.path.clone().unwrap_or_else(|| shell.name.clone());

    let cmd_output = if name.contains("fish") {
        let escaped = line.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("complete -C\"{escaped}\"");
        run_shell_command(&shell_bin, &["-c", &script], timeout, None)
    } else {
        Ok(String::new())
    };

    let Ok(raw) = cmd_output else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for line in raw.lines() {
        let mut parts = line.splitn(2, '\t');
        let value = parts.next().unwrap_or("").trim();
        let desc = parts.next().map(|d| d.trim()).filter(|d| !d.is_empty());
        if value.is_empty() || !seen.insert(value.to_string()) {
            continue;
        }
        items.push(ShellCompletion {
            value: value.to_string(),
            description: desc.map(|d| d.to_string()),
        });
    }
    items
}

// ------------------------------------------------------------------------------------------
// Detection helpers
// ------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn detect_shell_from_process_tree() -> Option<ShellInfo> {
    let mut pid = std::process::id();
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
    use ah_process_output::ReliableOutput;
    use std::process::Command;

    let parent_pid = unsafe { libc::getppid() as u32 };
    if parent_pid == 0 {
        return None;
    }

    let output = Command::new("ps")
        .arg("-p")
        .arg(parent_pid.to_string())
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
        Some(ShellInfo::new(
            trimmed.to_string(),
            None,
            format!("process:{parent_pid}"),
        ))
    }
}

#[cfg(windows)]
fn detect_shell_from_process_tree() -> Option<ShellInfo> {
    None
}

fn detect_shell_from_env() -> Option<ShellInfo> {
    if let Ok(shell) = std::env::var("SHELL") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() {
            return Some(ShellInfo::new(
                trimmed.rsplit('/').next().unwrap_or(trimmed).to_string(),
                Some(trimmed.to_string()),
                "env:SHELL".to_string(),
            ));
        }
    }

    if let Ok(comspec) = std::env::var("COMSPEC") {
        let trimmed = comspec.trim();
        if !trimmed.is_empty() {
            return Some(ShellInfo::new(
                trimmed.rsplit('\\').next().unwrap_or(trimmed).to_string(),
                Some(trimmed.to_string()),
                "env:COMSPEC".to_string(),
            ));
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

#[cfg(target_os = "linux")]
fn is_known_shell(raw_name: &str) -> bool {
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

    let base_name = Path::new(raw_name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(raw_name)
        .to_ascii_lowercase();

    KNOWN_SHELLS.iter().any(|known| *known == base_name)
}

// ------------------------------------------------------------------------------------------
// Command execution helpers
// ------------------------------------------------------------------------------------------

fn run_shell_command(
    shell_bin: &str,
    args: &[&str],
    timeout: Duration,
    cwd: Option<&Path>,
) -> Result<String> {
    let mut cmd = Command::new(shell_bin);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    run_with_timeout(cmd, timeout)
}

fn run_with_timeout(mut command: Command, timeout: Duration) -> Result<String> {
    let child = command.spawn().with_context(|| "failed to spawn shell for completion")?;

    // The worker thread consumes the `Child` via `wait_with_output`, so it
    // must own it outright. Keeping the `Child` behind a mutex that the worker
    // locks for the full duration of `wait_with_output` deadlocks the timeout
    // path: on timeout the main thread cannot acquire the lock to kill the
    // child until the child has already exited on its own - which is exactly
    // the runaway case the timeout exists to bound. This is acute on Windows,
    // where spawning a bash login shell can take seconds under load.
    //
    // Instead the worker keeps a lock-free `Child` and the main thread kills
    // by OS process id, which never blocks on the worker.
    let kill_handle = ChildKiller::new(&child);
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        let _ = tx.send(child.reliable_wait_with_output());
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => {
            if !output.status.success() {
                anyhow::bail!("shell completion command exited with {:?}", output.status);
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        Ok(Err(err)) => Err(err.into()),
        Err(_) => {
            // Timeout: terminate the child by pid so the worker's blocking
            // `wait_with_output` returns and the spawned thread can exit.
            kill_handle.kill();
            anyhow::bail!("shell completion command timed out");
        }
    }
}

/// Out-of-band killer for a spawned child, addressed by OS process id so it
/// never has to share ownership of the `Child` with the waiting worker thread.
struct ChildKiller {
    pid: u32,
}

impl ChildKiller {
    fn new(child: &std::process::Child) -> Self {
        Self { pid: child.id() }
    }

    #[cfg(unix)]
    fn kill(&self) {
        // SAFETY: `kill(2)` with SIGKILL on a pid is always safe to call; a
        // stale pid simply returns ESRCH, which we ignore.
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
        }
    }

    #[cfg(windows)]
    fn kill(&self) {
        // No Win32 process-handle plumbing here: shell out to `taskkill`,
        // which forcibly terminates the process tree by pid.
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &self.pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
