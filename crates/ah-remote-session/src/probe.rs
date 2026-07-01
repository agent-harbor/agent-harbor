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
use std::path::{Path, PathBuf};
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

/// Locate a bundled *portable* per-arch daemon matching `platform` by searching
/// for a `libexec/agent-harbor/<artifact>` file among the ancestors of `exe`.
///
/// The Nix `ah` package installs the fully-static (musl) daemon under
/// `$out/libexec/agent-harbor/ah-remote-session-daemon-<arch>-<os>` (see
/// `nix/packages.nix`), so from `$out/bin/ah` walking up to `$out` finds
/// `$out/libexec/agent-harbor/…`. Returns the first existing match, else `None`.
///
/// This is the deterministic core exercised by unit tests;
/// [`resolve_portable_daemon`] is the production wrapper that feeds it
/// `current_exe()`.
pub fn resolve_portable_daemon_near(exe: &Path, platform: &RemotePlatform) -> Option<PathBuf> {
    let artifact = platform.daemon_artifact();
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("libexec").join("agent-harbor").join(&artifact);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Resolve the bundled portable per-arch daemon for the *just-probed* remote
/// `platform`, relative to the running executable.
///
/// Production `ah ssh` uses this AFTER the OS/arch probe so a Nix-installed `ah`
/// (whose default daemon build is dynamically linked against the Nix ld-linux,
/// and thus cannot exec on a stock remote) deploys the portable static daemon
/// bundled next to it instead.
///
/// The explicit `AH_REMOTE_SESSION_DAEMON_BIN` override takes precedence: when
/// it is set this returns `None` so the caller's explicitly-resolved
/// `daemon_binary` wins (tests and packaged installs that pin a specific
/// daemon). It also returns `None` when no bundled artifact for this arch is
/// found next to the executable — e.g. a plain `cargo`-built `ah`/test binary
/// with no `libexec/agent-harbor/` sibling — so the caller falls back to its
/// configured `daemon_binary` unchanged.
pub fn resolve_portable_daemon(platform: &RemotePlatform) -> Option<PathBuf> {
    if std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN").is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    resolve_portable_daemon_near(&exe, platform)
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

    /// The arch-aware resolver finds the bundled portable daemon for the probed
    /// platform under `libexec/agent-harbor/` next to a (fake) `bin/ah` exe, and
    /// returns `None` for an arch that was not bundled (falling back to the
    /// caller's configured daemon).
    ///
    /// @tag ah-remote-session ssh-remote-sessions provision portable
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn resolve_portable_daemon_matches_probed_arch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        // Mirror the Nix layout: $out/bin/ah + $out/libexec/agent-harbor/<triple>.
        let bin_dir = root.join("bin");
        let libexec = root.join("libexec").join("agent-harbor");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&libexec).unwrap();
        let fake_exe = bin_dir.join("ah");
        std::fs::write(&fake_exe, b"#!/bin/sh\n").unwrap();
        let x86 = libexec.join("ah-remote-session-daemon-x86_64-linux");
        std::fs::write(&x86, b"static-daemon").unwrap();

        let linux_x86 = RemotePlatform {
            os: RemoteOs::Linux,
            arch: RemoteArch::X86_64,
        };
        let found = resolve_portable_daemon_near(&fake_exe, &linux_x86)
            .expect("bundled x86_64-linux daemon resolves");
        assert_eq!(found, x86);

        // An arch that was NOT bundled resolves to None (caller falls back).
        let linux_arm = RemotePlatform {
            os: RemoteOs::Linux,
            arch: RemoteArch::Aarch64,
        };
        assert!(
            resolve_portable_daemon_near(&fake_exe, &linux_arm).is_none(),
            "missing aarch64 bundle must fall back (None)"
        );

        // No libexec sibling at all (plain cargo/test layout) → None.
        let bare = tempfile::tempdir().unwrap();
        let bare_exe = bare.path().join("deps").join("some-test-bin");
        std::fs::create_dir_all(bare_exe.parent().unwrap()).unwrap();
        std::fs::write(&bare_exe, b"x").unwrap();
        assert!(
            resolve_portable_daemon_near(&bare_exe, &linux_x86).is_none(),
            "no libexec/agent-harbor sibling must yield None"
        );
    }
}
