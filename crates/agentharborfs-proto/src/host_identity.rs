// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proving **which** host serves a mount — the contract between a launcher
//! that starts a filesystem host and the host it started.
//!
//! # Why presence is not readiness
//!
//! A launcher used to declare a freshly spawned host ready as soon as
//! `<mount>\.agentharborfs\control` existed. That proves only that *some*
//! host serves the mount point. When another host already owns it — two
//! test processes picked the same free drive letter between checking it and
//! mounting it — the launcher's own host fails `FspFileSystemSetMountPoint`
//! with `STATUS_OBJECT_NAME_COLLISION` and exits, while the *other* host's
//! control file answers the readiness poll. The launcher then reported its
//! host ready and drove a workload through a mount it did not own
//! (agent-harbor-pm
//! `issues/2026-10-08-a-dedicated-winfsp-host-reports-ready-when-another-host-owns-its-drive-letter.md`).
//!
//! # The contract
//!
//! 1. The launcher generates a fresh, unguessable nonce (128 random bits)
//!    and passes it on the host's command line as
//!    [`INSTANCE_NONCE_ARG`]` <nonce>`.
//! 2. The host answers [`crate::Request::HostIdentity`] with its process id
//!    and that nonce, byte for byte ([`crate::HostIdentityResponse`]).
//! 3. The launcher reports the mount ready only when the host answering at
//!    the requested mount point [`identifies`] as the host it started. Any
//!    other answer means another host owns the mount point.
//! 4. A host whose mount point is already taken exits promptly with
//!    [`EXIT_MOUNT_POINT_IN_USE`], so a launcher can tell "the mount point is
//!    taken" from every other startup failure without parsing its log.
//!
//! The nonce is not a secret against the user's own processes (a process
//! of the same user can read the host's command line); it distinguishes
//! *instances*, so that no host started by someone else — including an
//! older host built before this contract, which answers with an error —
//! can be mistaken for the one this launcher started. The process id alone
//! cannot do that: ids are reused, and a launcher that lost the race may
//! already be looking at a host whose id it never saw.

use crate::HostIdentityResponse;

/// The host command-line option that carries the instance nonce.
pub const INSTANCE_NONCE_ARG: &str = "--instance-nonce";

/// The longest instance nonce a host accepts and a reply may carry, in
/// bytes. A launcher's nonce is 32 hex digits; the bound only keeps a reply
/// inside the control channel's fixed 4 KiB frame.
pub const MAX_INSTANCE_NONCE_LEN: usize = 128;

/// The exit code of a host whose mount point is already in use
/// (`FspFileSystemSetMountPoint` failed with `STATUS_OBJECT_NAME_COLLISION`).
///
/// 17 is `EEXIST`'s number, for the mnemonic. It collides with none of the
/// codes a host otherwise exits with: 1 for any other error returned from
/// `main`, 2 for a command-line error (clap), 101 for a panic, and the 1 a
/// launcher passes to `TerminateProcess`.
pub const EXIT_MOUNT_POINT_IN_USE: u32 = 17;

/// Check that `nonce` is acceptable as an instance nonce: 1 to
/// [`MAX_INSTANCE_NONCE_LEN`] ASCII letters, digits, `-` or `_`.
///
/// The character set keeps the value inert on a command line (no quoting,
/// no separators) and in a log line.
pub fn validate_instance_nonce(nonce: &str) -> Result<(), String> {
    if nonce.is_empty() {
        return Err("the instance nonce is empty".to_string());
    }
    if nonce.len() > MAX_INSTANCE_NONCE_LEN {
        return Err(format!(
            "the instance nonce is {} bytes; at most {MAX_INSTANCE_NONCE_LEN} are allowed",
            nonce.len()
        ));
    }
    if let Some(bad) =
        nonce.chars().find(|c| !(c.is_ascii_alphanumeric() || *c == '-' || *c == '_'))
    {
        return Err(format!(
            "the instance nonce contains {bad:?}; only ASCII letters, digits, '-' and '_' are allowed"
        ));
    }
    Ok(())
}

/// Whether `reply` identifies the host a launcher started as process
/// `expected_pid` with instance nonce `expected_nonce`.
///
/// Both must match. An empty `expected_nonce` never matches: two hosts
/// started without a nonce would otherwise identify as each other.
pub fn identifies(reply: &HostIdentityResponse, expected_pid: u32, expected_nonce: &[u8]) -> bool {
    !expected_nonce.is_empty()
        && reply.pid == expected_pid
        && reply.instance_nonce.as_slice() == expected_nonce
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(pid: u32, nonce: &[u8]) -> HostIdentityResponse {
        HostIdentityResponse {
            pid,
            instance_nonce: nonce.to_vec(),
        }
    }

    #[test]
    fn the_started_host_identifies_as_itself() {
        assert!(identifies(&reply(42, b"00ff"), 42, b"00ff"));
    }

    /// The defect's shape: another host owns the mount point and answers.
    #[test]
    fn another_hosts_nonce_is_not_ours() {
        assert!(!identifies(&reply(7, b"aaaa"), 42, b"00ff"));
        // Even if the other host's id happens to equal the one we spawned
        // (an id reused after our host exited), its nonce gives it away.
        assert!(!identifies(&reply(42, b"aaaa"), 42, b"00ff"));
    }

    #[test]
    fn our_nonce_from_another_process_is_not_ours() {
        assert!(!identifies(&reply(7, b"00ff"), 42, b"00ff"));
    }

    /// A host started without a nonce (an older launcher, or by hand)
    /// replies with an empty one; it must not match a launcher that also
    /// has none.
    #[test]
    fn an_empty_nonce_never_identifies() {
        assert!(!identifies(&reply(42, b""), 42, b""));
    }

    #[test]
    fn nonce_validation() {
        assert!(validate_instance_nonce("0123456789abcdef0123456789abcdef").is_ok());
        assert!(validate_instance_nonce("a-b_C").is_ok());
        assert!(validate_instance_nonce("").is_err());
        assert!(validate_instance_nonce(&"a".repeat(MAX_INSTANCE_NONCE_LEN)).is_ok());
        assert!(validate_instance_nonce(&"a".repeat(MAX_INSTANCE_NONCE_LEN + 1)).is_err());
        assert!(validate_instance_nonce("has space").is_err());
        assert!(validate_instance_nonce("quote\"").is_err());
        assert!(validate_instance_nonce("caf\u{e9}").is_err());
    }
}
