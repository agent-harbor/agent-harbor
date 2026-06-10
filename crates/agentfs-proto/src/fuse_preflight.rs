// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FUSE preflight capability probe.
//!
//! Determines, at runtime, whether this host can successfully mount an AgentFS
//! FUSE filesystem with the options the daemon actually requests — most
//! importantly `allow_other`, which AgentFS sets so that sandboxed agent
//! processes (potentially running under a different uid) can see the mount.
//!
//! On Linux, `allow_other`/`allow_root` are only honored by `fusermount` when
//! the caller is root **or** `user_allow_other` is enabled in `/etc/fuse.conf`.
//! A host that lacks that line cannot mount AgentFS in its default
//! configuration, and the mount fails with:
//!
//! ```text
//! fusermount3: option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf
//! ```
//!
//! This probe is the single source of truth consumed by:
//!   * `ah health` — surfaces a clear diagnostic + remediation;
//!   * `scripts/run-test-suite.sh` — exports `AH_TEST_FUSE_UNAVAILABLE` so
//!     FUSE-dependent tests record a *tracked* skip rather than failing/hanging;
//!   * the agentfs FUSE integration tests' skip guard;
//!   * CLI surfaces (`ah agent start`, `ah sandbox`, agent launchers) that need
//!     to fail loudly with remediation when FUSE is explicitly requested.

/// Env var the test runner sets when the preflight probe determines FUSE is
/// unusable on this host. Its (non-empty) value is a short human-readable
/// reason. FUSE-dependent tests consult it via the `ci_skip_tracker` skip
/// macros so the skip is tracked and visible.
pub const FUSE_UNAVAILABLE_ENV: &str = "AH_TEST_FUSE_UNAVAILABLE";

/// Outcome of a FUSE preflight probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusePreflight {
    /// `true` when a FUSE mount with AgentFS's default options (`allow_other`)
    /// is expected to succeed on this host.
    pub usable: bool,
    /// Human-readable reason when `!usable` (suitable for skip records and
    /// diagnostics). `None` when usable.
    pub reason: Option<String>,
    /// Concrete remediation steps when `!usable`. `None` when usable.
    pub remediation: Option<String>,
}

impl FusePreflight {
    fn ok() -> Self {
        Self {
            usable: true,
            reason: None,
            remediation: None,
        }
    }

    fn unusable(reason: impl Into<String>, remediation: impl Into<String>) -> Self {
        Self {
            usable: false,
            reason: Some(reason.into()),
            remediation: Some(remediation.into()),
        }
    }

    /// A one-line summary combining reason and remediation, for logs/skips.
    pub fn summary(&self) -> Option<String> {
        match (&self.reason, &self.remediation) {
            (Some(r), Some(fix)) => Some(format!("{r}. Remediation: {fix}")),
            (Some(r), None) => Some(r.clone()),
            _ => None,
        }
    }
}

/// Probe whether AgentFS can mount a FUSE filesystem on this host with its
/// default options.
pub fn probe() -> FusePreflight {
    probe_impl()
}

/// Returns `Some(reason)` if FUSE is unusable on this host, or `None` if it is
/// expected to work. Honors the `AH_TEST_FUSE_UNAVAILABLE` env var first (set
/// by the test runner's startup probe) so individual tests and the live probe
/// agree without each having to re-run the full check.
pub fn unavailable_reason() -> Option<String> {
    if let Ok(detail) = std::env::var(FUSE_UNAVAILABLE_ENV) {
        if !detail.is_empty() {
            return Some(detail);
        }
    }
    probe().summary()
}

#[cfg(target_os = "linux")]
fn probe_impl() -> FusePreflight {
    use std::path::Path;

    if !Path::new("/dev/fuse").exists() {
        return FusePreflight::unusable(
            "/dev/fuse is missing (FUSE kernel module not available)",
            "Load the kernel module with `modprobe fuse`, or run on a host with FUSE support.",
        );
    }

    if std::fs::OpenOptions::new().read(true).write(true).open("/dev/fuse").is_err() {
        return FusePreflight::unusable(
            "/dev/fuse exists but is not readable/writable by the current user",
            "Add your user to the `fuse` group (or adjust /dev/fuse permissions) and re-login.",
        );
    }

    // AgentFS mounts with `allow_other`. On Linux that is only permitted for
    // root, or when `/etc/fuse.conf` enables `user_allow_other`.
    let is_root = unsafe { libc::geteuid() } == 0;
    if !is_root && !user_allow_other_enabled() {
        return FusePreflight::unusable(
            "AgentFS mounts use `allow_other`, but `user_allow_other` is not enabled in /etc/fuse.conf and this process is not root",
            "Enable it by uncommenting (or adding) a `user_allow_other` line in /etc/fuse.conf. \
             On a Nix-managed host set `programs.fuse.userAllowOther = true;` (NixOS) and rebuild, \
             then re-run.",
        );
    }

    FusePreflight::ok()
}

/// Returns true if `/etc/fuse.conf` contains an active (uncommented)
/// `user_allow_other` directive.
#[cfg(target_os = "linux")]
fn user_allow_other_enabled() -> bool {
    match std::fs::read_to_string("/etc/fuse.conf") {
        Ok(contents) => contents.lines().any(|line| {
            let trimmed = line.trim();
            !trimmed.starts_with('#')
                && trimmed.split_whitespace().next() == Some("user_allow_other")
        }),
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn probe_impl() -> FusePreflight {
    use std::path::Path;

    if Path::new("/Library/Filesystems/macfuse.fs").exists()
        || Path::new("/Library/Filesystems/fuse-t.fs").exists()
    {
        FusePreflight::ok()
    } else {
        FusePreflight::unusable(
            "macFUSE/FUSE-T is not installed",
            "Install with `brew install --cask macfuse` and reboot to enable the system extension.",
        )
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe_impl() -> FusePreflight {
    FusePreflight::unusable(
        "FUSE-backed AgentFS is not supported on this platform",
        "Use a Linux or macOS host for the FUSE backend.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_some_when_unusable() {
        let p = FusePreflight::unusable("nope", "do x");
        assert_eq!(p.summary().as_deref(), Some("nope. Remediation: do x"));
        assert!(!p.usable);
    }

    #[test]
    fn summary_is_none_when_usable() {
        assert!(FusePreflight::ok().summary().is_none());
    }
}
