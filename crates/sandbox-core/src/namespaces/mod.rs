// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux namespace management for sandbox isolation.

use nix::sched::{CloneFlags, unshare};
use nix::unistd::{Gid, Uid, getuid, setresgid, setresuid};
use tracing::{debug, info, warn};

use crate::Result;
use crate::error::Error;

/// Configuration for namespace isolation
///
/// Note: Enabling user_ns allows unprivileged users to create other namespaces
/// within the same unshare() call, since they become "root" within the new user namespace.
/// This is crucial for sandboxing to work without requiring CAP_SYS_ADMIN in the parent namespace.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct NamespaceConfig {
    /// Enable user namespace isolation
    ///
    /// When enabled, allows creation of other namespaces by unprivileged users.
    /// The process becomes root within the user namespace and can create mount, PID, etc. namespaces.
    pub user_ns: bool,
    /// Enable mount namespace isolation
    pub mount_ns: bool,
    /// Enable PID namespace isolation
    pub pid_ns: bool,
    /// Enable UTS namespace isolation
    pub uts_ns: bool,
    /// Enable IPC namespace isolation
    pub ipc_ns: bool,
    /// Enable network namespace isolation
    ///
    /// When enabled, creates an isolated network stack with only loopback available by default.
    /// This prevents the sandboxed process from accessing the host network.
    /// Use slirp4netns to provide internet access when needed.
    pub net_ns: bool,
    /// Enable time namespace isolation (optional, newer kernel feature)
    pub time_ns: bool,
    /// UID mapping for user namespace
    pub uid_map: Option<String>,
    /// GID mapping for user namespace
    pub gid_map: Option<String>,
}

/// Parse the inside-ns id from the first line of a uid_map / gid_map string.
///
/// The proc map format is `inside_id outside_id count` per line; we only ever
/// write a single line, so the first whitespace-delimited token is the
/// inside-ns id we just established. Returns `None` when the input is empty
/// or the first token is not a valid `u32` (defensive — callers fall back to
/// the real UID/GID when this happens).
pub(crate) fn parse_inside_id(map: &str) -> Option<u32> {
    map.lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .and_then(|tok| tok.parse::<u32>().ok())
}

/// Manager for Linux namespaces
pub struct NamespaceManager {
    config: NamespaceConfig,
}

impl NamespaceManager {
    /// Create a new namespace manager with the given configuration
    pub fn new(config: NamespaceConfig) -> Self {
        Self { config }
    }

    /// Enter all configured namespaces in a single unshare() call
    ///
    /// This creates ALL namespaces (user, mount, PID, UTS, IPC) in one atomic operation.
    /// User namespaces (CLONE_NEWUSER) enable unprivileged creation since Linux 3.8.
    /// When CLONE_NEWUSER is included, the process becomes "root" within the user namespace,
    /// allowing creation of other namespaces without CAP_SYS_ADMIN in the parent namespace.
    ///
    /// After namespace creation, UID/GID mappings are set up if user namespaces are enabled.
    pub fn enter_namespaces(&self) -> Result<()> {
        info!("Entering namespaces: {:?}", self.config);

        let mut flags = CloneFlags::empty();

        if self.config.user_ns {
            flags |= CloneFlags::CLONE_NEWUSER;
        }
        if self.config.mount_ns {
            flags |= CloneFlags::CLONE_NEWNS;
        }
        if self.config.pid_ns {
            flags |= CloneFlags::CLONE_NEWPID;
        }
        if self.config.uts_ns {
            flags |= CloneFlags::CLONE_NEWUTS;
        }
        if self.config.ipc_ns {
            flags |= CloneFlags::CLONE_NEWIPC;
        }
        if self.config.net_ns {
            flags |= CloneFlags::CLONE_NEWNET;
        }
        if self.config.time_ns {
            // TIME namespace requires kernel 5.6+
            // Note: CLONE_NEWTIME may not be available in older nix versions
            warn!("TIME namespace requested but not supported in this nix version");
        }

        if !flags.is_empty() {
            unshare(flags).map_err(|e| {
                warn!("Failed to unshare namespaces: {}", e);
                Error::Namespace(format!("Failed to unshare namespaces: {}", e))
            })?;
        }

        // Set up user namespace mappings if enabled
        if self.config.user_ns {
            self.setup_user_mappings()?;
        }

        debug!("Successfully entered namespaces");
        Ok(())
    }

    /// Set up UID/GID mappings for user namespace
    ///
    /// After creating a user namespace, we need to establish UID/GID mappings
    /// by writing to /proc/self/uid_map and /proc/self/gid_map. This tells the kernel
    /// how to map UIDs/GIDs between the parent and child namespaces.
    ///
    /// This operation requires CAP_SETUID/CAP_SETGID capabilities or root privileges
    /// in the parent namespace. However, if the user namespace was created by an
    /// unprivileged user, they can only map their own UID/GID (no privilege escalation).
    ///
    /// After writing the maps, the function calls `setresuid`/`setresgid` to anchor
    /// the inside-ns identity for the rest of setup. The values come from the
    /// configured map's first line ("inside_uid outside_uid count" → the first
    /// field) so identity mappings (`real_uid real_uid 1`) and devcontainer-style
    /// mappings (`0 real_uid 1`) both work without the caller having to keep two
    /// settings in sync.
    fn setup_user_mappings(&self) -> Result<()> {
        // For user namespaces, we need to write to /proc/self/uid_map and /proc/self/gid_map
        // This must be done after unshare but before executing the child

        let inside_uid = if let Some(uid_map) = &self.config.uid_map {
            self.write_mapping("/proc/self/uid_map", uid_map)?;
            parse_inside_id(uid_map).unwrap_or_else(|| getuid().as_raw())
        } else {
            // Default mapping: identity-map the caller's real UID into the
            // namespace so `getuid()` inside returns the same number as
            // outside. Programs that branch on `getuid() == 0` (Claude Code's
            // `--dangerously-skip-permissions` guard, npm's root warnings,
            // etc.) then see the user's normal UID and behave normally.
            // Format: <inside_ns_uid> <outside_ns_uid> <count>
            // So "1000 1000 1" means: UID 1000 inside -> UID 1000 outside.
            let uid = getuid().as_raw();
            let default_uid_map = format!("{} {} 1", uid, uid);
            self.write_mapping("/proc/self/uid_map", &default_uid_map)?;
            uid
        };

        // Since Linux 3.19, unprivileged user namespaces must write "deny" to setgroups
        // before writing to gid_map. Older kernels may not support this file; ignore ENOENT.
        if let Err(err) = self.write_mapping("/proc/self/setgroups", "deny") {
            match err {
                Error::Namespace(ref msg) if msg.contains("No such file") => {
                    // Ignore on kernels without setgroups support.
                }
                _ => return Err(err),
            }
        }

        let inside_gid = if let Some(gid_map) = &self.config.gid_map {
            self.write_mapping("/proc/self/gid_map", gid_map)?;
            parse_inside_id(gid_map).unwrap_or_else(|| nix::unistd::getgid().as_raw())
        } else {
            // Default: identity-map the caller's real GID, same reasoning as uid_map.
            let gid = nix::unistd::getgid().as_raw();
            let default_gid_map = format!("{} {} 1", gid, gid);
            self.write_mapping("/proc/self/gid_map", &default_gid_map)?;
            gid
        };

        // Anchor the inside-ns identity. For identity mappings this is a no-op
        // (the kernel already mapped the outside UID to itself), for
        // 0-to-real_uid mappings this drops to UID 0 inside the ns just as the
        // original code did.
        // Complete the group transition before the UID transition can remove
        // CAP_SETGID from the namespace credentials.
        let target_gid = Gid::from_raw(inside_gid);
        setresgid(target_gid, target_gid, target_gid).map_err(|e| {
            warn!("Failed to set gid to {}: {}", inside_gid, e);
            Error::Namespace(format!("Failed to set gid to {}: {}", inside_gid, e))
        })?;

        let target_uid = Uid::from_raw(inside_uid);
        setresuid(target_uid, target_uid, target_uid).map_err(|e| {
            warn!("Failed to set uid to {}: {}", inside_uid, e);
            Error::Namespace(format!("Failed to set uid to {}: {}", inside_uid, e))
        })?;

        debug!(
            "User namespace mappings configured (inside uid={}, gid={})",
            inside_uid, inside_gid
        );
        Ok(())
    }

    /// Write a mapping to a proc file
    fn write_mapping(&self, path: &str, content: &str) -> Result<()> {
        use std::fs::OpenOptions;
        use std::io::Write;

        let mut file = OpenOptions::new().write(true).open(path).map_err(|e| {
            warn!("Failed to open {}: {}", path, e);
            Error::Namespace(format!("Failed to open {}: {}", path, e))
        })?;

        file.write_all(content.as_bytes()).map_err(|e| {
            warn!("Failed to write to {}: {}", path, e);
            Error::Namespace(format!("Failed to write to {}: {}", path, e))
        })?;

        debug!("Wrote mapping to {}: {}", path, content);
        Ok(())
    }

    /// Check if the current process is running in the expected namespaces
    pub fn verify_namespaces(&self) -> Result<()> {
        // Read namespace IDs from /proc/self/ns/*
        // This is a basic verification - in a real implementation we'd check
        // that we're in different namespaces from the parent

        if self.config.pid_ns {
            let pid_ns = std::fs::read_link("/proc/self/ns/pid")
                .map_err(|e| Error::Namespace(format!("Failed to read PID namespace: {}", e)))?;
            debug!("PID namespace: {:?}", pid_ns);
        }

        if self.config.user_ns {
            let user_ns = std::fs::read_link("/proc/self/ns/user")
                .map_err(|e| Error::Namespace(format!("Failed to read user namespace: {}", e)))?;
            debug!("User namespace: {:?}", user_ns);
        }

        if self.config.mount_ns {
            let mount_ns = std::fs::read_link("/proc/self/ns/mnt")
                .map_err(|e| Error::Namespace(format!("Failed to read mount namespace: {}", e)))?;
            debug!("Mount namespace: {:?}", mount_ns);
        }

        if self.config.net_ns {
            let net_ns = std::fs::read_link("/proc/self/ns/net")
                .map_err(|e| Error::Namespace(format!("Failed to read net namespace: {}", e)))?;
            debug!("Network namespace: {:?}", net_ns);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that NamespaceManager can be created with a custom configuration
    /// and correctly stores all enabled namespace flags.
    #[test]
    fn test_namespace_manager_creation() {
        let config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            net_ns: true,
            ..Default::default()
        };
        let manager = NamespaceManager::new(config);
        // Just verify creation - actual namespace operations require root/sudo
        assert!(manager.config.user_ns);
        assert!(manager.config.mount_ns);
        assert!(manager.config.pid_ns);
        assert!(manager.config.net_ns);
    }

    #[test]
    fn parse_inside_id_handles_identity_mapping() {
        // The identity mapping ah-cli writes for unprivileged sandboxes.
        assert_eq!(parse_inside_id("1000 1000 1"), Some(1000));
    }

    #[test]
    fn parse_inside_id_handles_zero_to_real_uid_mapping() {
        // The legacy devcontainer-style mapping; first field is the inside-ns UID.
        assert_eq!(parse_inside_id("0 1000 1"), Some(0));
    }

    #[test]
    fn parse_inside_id_ignores_subsequent_lines() {
        // 2-UID subordinate mapping — only the first line is the one our
        // privilege-anchor `setresuid` cares about.
        let map = "0 100000 1\n1 1000 1";
        assert_eq!(parse_inside_id(map), Some(0));
    }

    #[test]
    fn parse_inside_id_returns_none_on_garbage() {
        assert_eq!(parse_inside_id(""), None);
        assert_eq!(parse_inside_id("not a number 1 1"), None);
    }
}
