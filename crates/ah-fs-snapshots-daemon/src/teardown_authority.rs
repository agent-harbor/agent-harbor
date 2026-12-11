// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may stop a FUSE host or an interpose session the daemon started.
//!
//! SECURITY: the daemon's own records decide, never the mount point or
//! socket path a teardown request names. Each FUSE host and interpose session
//! remembers the uid it was started for: its mount request's `uid`, which the
//! dispatcher matched against the requesting peer's credentials before it
//! started anything (`server::authorize_requested_identity`). Only that uid,
//! root, or the daemon itself may stop it. Without this check any peer of the
//! daemon socket could stop every other user's sessions, by naming their
//! mount point or by sending the unaddressed request an older client sends
//! for "every session" (see the issue record
//! `issues/2026-12-10-the-root-daemon-unmounts-whatever-is-mounted-at-a-fuse-callers-mount-point.org`).

/// The authority a teardown request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeardownAuthority {
    /// The daemon itself (its shutdown) or a root peer: may stop any host.
    Any,
    /// An unprivileged peer: may stop only the hosts started for this uid.
    Owner(u32),
}

impl TeardownAuthority {
    /// Whether this authority may stop a host started for `owner_uid`.
    pub fn may_stop(self, owner_uid: u32) -> bool {
        match self {
            Self::Any => true,
            Self::Owner(uid) => uid == owner_uid,
        }
    }

    /// The refusal message for a host at `target` started for `owner_uid`,
    /// which this authority may not stop.
    pub fn refusal(self, what: &str, target: &str, owner_uid: u32) -> String {
        let requester = match self {
            Self::Any => "the daemon".to_string(),
            Self::Owner(uid) => format!("peer uid {uid}"),
        };
        format!(
            "unmount refused: the {what} at {target} was started for uid {owner_uid}; \
             {requester} may stop only its own"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::TeardownAuthority;

    #[test]
    fn only_the_owner_or_root_may_stop_a_host() {
        assert!(TeardownAuthority::Any.may_stop(0));
        assert!(TeardownAuthority::Any.may_stop(1000));
        assert!(TeardownAuthority::Owner(1000).may_stop(1000));
        assert!(!TeardownAuthority::Owner(1000).may_stop(1001));
        assert!(!TeardownAuthority::Owner(1000).may_stop(0));
    }
}
