// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote OS/arch probe over [`RemoteExecutor`].
//!
//! Before deploying the daemon binary we must know which artifact matches the
//! remote host. On POSIX hosts a single `uname -sm` yields both the kernel name
//! and the machine architecture; on Windows we fall back to the architecture
//! environment variable. The probe result selects the daemon artifact name
//! (`select_daemon_artifact`).

use ah_remote_exec::{RemoteExecutor, Result};
use std::time::Duration;

/// The probed OS family of the remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOs {
    /// A Linux kernel (`uname -s` == `Linux`).
    Linux,
    /// A macOS / Darwin kernel (`uname -s` == `Darwin`).
    Macos,
    /// A Windows host.
    Windows,
}

/// The probed CPU architecture of the remote host, normalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteArch {
    /// 64-bit x86 (`x86_64` / `amd64` / `AMD64`).
    X86_64,
    /// 64-bit ARM (`aarch64` / `arm64`).
    Aarch64,
}

/// The full OS/arch probe result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemotePlatform {
    /// Probed OS family.
    pub os: RemoteOs,
    /// Probed architecture.
    pub arch: RemoteArch,
}

impl RemotePlatform {
    /// The daemon artifact basename for this platform, e.g.
    /// `ah-remote-session-daemon-x86_64-linux`. The launcher uploads the local
    /// file matching this triple.
    pub fn daemon_artifact(&self) -> String {
        let os = match self.os {
            RemoteOs::Linux => "linux",
            RemoteOs::Macos => "macos",
            RemoteOs::Windows => "windows",
        };
        let arch = match self.arch {
            RemoteArch::X86_64 => "x86_64",
            RemoteArch::Aarch64 => "aarch64",
        };
        format!("ah-remote-session-daemon-{arch}-{os}")
    }
}

/// Parse a POSIX `uname -sm` line (e.g. `Linux x86_64`) into a platform.
pub fn parse_uname_sm(line: &str) -> Option<RemotePlatform> {
    let mut parts = line.split_whitespace();
    let kernel = parts.next()?;
    let machine = parts.next()?;

    let os = match kernel {
        "Linux" => RemoteOs::Linux,
        "Darwin" => RemoteOs::Macos,
        _ => return None,
    };
    let arch = normalize_arch(machine)?;
    Some(RemotePlatform { os, arch })
}

/// Normalize an architecture token from `uname -m` / `$PROCESSOR_ARCHITECTURE`.
pub fn normalize_arch(machine: &str) -> Option<RemoteArch> {
    match machine.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Some(RemoteArch::X86_64),
        "aarch64" | "arm64" => Some(RemoteArch::Aarch64),
        _ => None,
    }
}

/// Probe the remote host's OS/arch over the given executor.
///
/// Runs `uname -sm` (POSIX) and parses the result. Windows hosts — which do not
/// have `uname` — are detected by the executor's command wrapping returning a
/// PowerShell error; for v1 the Linux/macOS path is what M1 exercises, and a
/// Windows host is probed via `$env:PROCESSOR_ARCHITECTURE` by the caller in a
/// later milestone. Here we keep the POSIX probe, which is the M1 scope.
pub async fn probe_platform(executor: &dyn RemoteExecutor) -> Result<RemotePlatform> {
    let out = executor.exec("uname -sm", Duration::from_secs(15)).await?;
    let line = out.stdout_trimmed();
    parse_uname_sm(line).ok_or_else(|| {
        ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "could not parse remote platform from `uname -sm` output: {:?}",
            line
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @tag ah-remote-session ssh-remote-sessions m1 probe
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn parses_linux_x86_64() {
        let p = parse_uname_sm("Linux x86_64").unwrap();
        assert_eq!(p.os, RemoteOs::Linux);
        assert_eq!(p.arch, RemoteArch::X86_64);
        assert_eq!(p.daemon_artifact(), "ah-remote-session-daemon-x86_64-linux");
    }

    /// @tag ah-remote-session ssh-remote-sessions m1 probe
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn parses_darwin_arm64() {
        let p = parse_uname_sm("Darwin arm64").unwrap();
        assert_eq!(p.os, RemoteOs::Macos);
        assert_eq!(p.arch, RemoteArch::Aarch64);
        assert_eq!(
            p.daemon_artifact(),
            "ah-remote-session-daemon-aarch64-macos"
        );
    }

    /// @tag ah-remote-session ssh-remote-sessions m1 probe
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn rejects_unknown_kernel() {
        assert!(parse_uname_sm("Plan9 x86_64").is_none());
    }
}
