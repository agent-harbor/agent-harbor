// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 5: the test refuses to run as root or under an elevation tool.
//!
//! Every other layer assumes the test process is an ordinary user: the
//! read-only host view is enforced by a user-namespace sandbox that a root
//! caller could step around, and the layer-1 marker is "not writable by the
//! test user" only when the test user is not its owner. So this check runs
//! first.
//!
//! The facts are captured into [`PrivilegeFacts`] so the decision is a pure
//! function the fail-closed tests can drive with a forged `euid` or a forged
//! `SUDO_USER` without ever becoming root.

use std::ffi::OsString;

/// Environment variables an elevation tool leaves behind. Any variable whose
/// name starts with `SUDO_` counts as well (`SUDO_USER`, `SUDO_UID`,
/// `SUDO_COMMAND`, ...), see sudo(8) "ENVIRONMENT"; `doas` sets `DOAS_USER`
/// and `pkexec` sets `PKEXEC_UID`.
pub const ELEVATION_ENV_VARS: &[&str] = &["DOAS_USER", "PKEXEC_UID"];

/// Prefix of the variables `sudo` exports to the command it runs.
pub const SUDO_ENV_PREFIX: &str = "SUDO_";

/// The identity and environment the decision is made on.
#[derive(Debug, Clone)]
pub struct PrivilegeFacts {
    /// Real user id.
    pub uid: u32,
    /// Effective user id.
    pub euid: u32,
    /// The process environment (names and values, possibly non-UTF-8).
    pub env: Vec<(OsString, OsString)>,
}

impl PrivilegeFacts {
    /// The facts of the current process.
    pub fn current() -> Self {
        // SAFETY: getuid(2) and geteuid(2) cannot fail and have no
        // preconditions.
        let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
        Self {
            uid,
            euid,
            env: std::env::vars_os().collect(),
        }
    }
}

/// Refuse root (real or effective) and any sign of an elevation tool.
pub fn check_unprivileged(facts: &PrivilegeFacts) -> Result<(), String> {
    if facts.euid == 0 || facts.uid == 0 {
        return Err(format!(
            "the test runs as root (uid={}, euid={}); run it as an ordinary user",
            facts.uid, facts.euid
        ));
    }
    let elevated: Vec<String> = facts
        .env
        .iter()
        .filter_map(|(name, _)| name.to_str())
        .filter(|name| name.starts_with(SUDO_ENV_PREFIX) || ELEVATION_ENV_VARS.contains(name))
        .map(str::to_string)
        .collect();
    if !elevated.is_empty() {
        return Err(format!(
            "the test was started through an elevation tool ({} set); run it as an ordinary \
             user without sudo",
            elevated.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(uid: u32, euid: u32, env: &[(&str, &str)]) -> PrivilegeFacts {
        PrivilegeFacts {
            uid,
            euid,
            env: env.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect(),
        }
    }

    #[test]
    fn ordinary_user_passes() {
        assert!(check_unprivileged(&facts(1000, 1000, &[("HOME", "/home/u")])).is_ok());
    }

    #[test]
    fn root_and_setuid_root_are_refused() {
        for (uid, euid) in [(0, 0), (1000, 0), (0, 1000)] {
            let err = check_unprivileged(&facts(uid, euid, &[])).expect_err("root accepted");
            assert!(err.contains("runs as root"), "{err}");
        }
    }

    #[test]
    fn every_elevation_variable_is_refused() {
        for name in [
            "SUDO_USER",
            "SUDO_UID",
            "SUDO_COMMAND",
            "SUDO_GID",
            "DOAS_USER",
            "PKEXEC_UID",
        ] {
            let err = check_unprivileged(&facts(1000, 1000, &[(name, "x")]))
                .expect_err("elevation accepted");
            assert!(err.contains(name), "{name}: {err}");
        }
    }
}
