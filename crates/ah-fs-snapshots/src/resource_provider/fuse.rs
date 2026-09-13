// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AgentHarborFS-FUSE resource provider — Task-Resource-Management M2.
//!
//! # Identity mechanism (R3)
//!
//! - **Owning branch (R3.1)** is the mount-path component `agentharborfs-fuse-<branch>`.
//! - **`ah-owner` (R3.2)** is the mount living under the AH cache dir.
//!
//! # Inventory source
//!
//! The mount table — `mount(8)` on macOS, `/proc/mounts` on Linux — filtered to
//! AgentHarborFS-FUSE mounts under the AH cache dir. The pure parse
//! ([`parse_fuse_mounts`]) turns either table shape into discovered mount
//! resources; `destroy` unmounts (idempotent when already gone).

use std::sync::Arc;

use ah_fs_snapshots_traits::{Error, Result};

use super::{
    CommandRunner, DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, ResourceHandle,
    ResourcePlan, ResourceProvider, ResourceProviderKind, SystemCommandRunner, is_absent_error,
    validate_embeddable_branch_id,
};

/// The mount-path prefix that carries the owning-branch id (R3.1).
pub const FUSE_MOUNT_PREFIX: &str = "agentharborfs-fuse-";
/// The AH cache-dir marker scoping a FUSE mount to this deployment (R3.2).
pub const AH_CACHE_MARKER: &str = "/.cache/agent-harbor/";
/// The FUSE filesystem type substring identifying an AgentHarborFS FUSE mount.
pub const AGENTHARBORFS_FUSE_FSTYPE: &str = "agentharborfs";

/// A parsed AgentHarborFS-FUSE mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuseMount {
    /// The mount point path.
    pub mount_point: String,
    /// The owning-branch id recovered from the path (R3.1).
    pub owning_branch_id: Option<String>,
}

/// Recover the owning-branch id from a FUSE mount path (R3.1).
pub fn fuse_owning_branch_from_path(mount_point: &str) -> Option<String> {
    mount_point
        .split('/')
        .find_map(|c| c.strip_prefix(FUSE_MOUNT_PREFIX))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Parse a mount table into AgentHarborFS-FUSE mounts under the AH cache dir.
///
/// Handles both shapes:
/// - macOS `mount(8)`: `agentharborfs@… on /path (fuse, …)` or `/dev/… on /path (…)`.
///   The mount point is the field after `on`.
/// - Linux `/proc/mounts`: `dev /path fstype opts 0 0`; the mount point is the
///   second whitespace field.
///
/// A line is an AgentHarborFS-FUSE mount when it mentions the AgentHarborFS/FUSE fstype and
/// its mount point is under `cache_marker`.
pub fn parse_fuse_mounts(mount_table: &str, cache_marker: &str) -> Vec<FuseMount> {
    let mut mounts = Vec::new();
    for line in mount_table.lines() {
        let lower = line.to_ascii_lowercase();
        let looks_fuse = lower.contains("fuse") || lower.contains(AGENTHARBORFS_FUSE_FSTYPE);
        if !looks_fuse {
            continue;
        }
        // Extract the mount point for either table shape.
        let mount_point = if let Some(rest) = line.split(" on ").nth(1) {
            // macOS: "<dev> on <mountpoint> (opts)"
            rest.split(" (").next().unwrap_or(rest).trim().to_string()
        } else {
            // Linux /proc/mounts: "<dev> <mountpoint> <fstype> …"
            match line.split_whitespace().nth(1) {
                Some(mp) => mp.to_string(),
                None => continue,
            }
        };
        if mount_point.is_empty() || !mount_point.contains(cache_marker) {
            continue;
        }
        let owning_branch_id = fuse_owning_branch_from_path(&mount_point);
        mounts.push(FuseMount {
            mount_point,
            owning_branch_id,
        });
    }
    mounts
}

/// The AgentHarborFS-FUSE resource provider.
pub struct FuseResourceProvider {
    runner: Arc<dyn CommandRunner>,
}

impl Default for FuseResourceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FuseResourceProvider {
    /// Create a provider over the real system commands.
    pub fn new() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
        }
    }

    /// Create a provider over an injected command runner (tests).
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self { runner }
    }

    /// Pure inventory core: mount table → discovered FUSE mount resources.
    pub fn mounts_from_table(
        &self,
        mount_table: &str,
        cache_marker: &str,
    ) -> Vec<DiscoveredResource> {
        parse_fuse_mounts(mount_table, cache_marker)
            .into_iter()
            .map(|m| {
                let creation_time =
                    std::fs::metadata(&m.mount_point).and_then(|md| md.modified()).ok();
                DiscoveredResource {
                    kind: ResourceProviderKind::AgentHarborFsFuse,
                    resource_kind: "mount".to_string(),
                    identity: m.mount_point,
                    owning_branch_id: m.owning_branch_id,
                    deployment_id: None,
                    lease_id: None,
                    lease_expires_at: None,
                    creation_time,
                    teardown_rank: 0,
                }
            })
            .collect()
    }

    fn read_mount_table(&self) -> String {
        // Prefer the kernel table directly on Linux; fall back to `mount(8)`.
        #[cfg(target_os = "linux")]
        if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
            return contents;
        }
        self.runner.run("mount", &[]).stdout
    }
}

#[async_trait::async_trait]
impl ResourceProvider for FuseResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::AgentHarborFsFuse
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        let base = dirs::cache_dir()
            .map(|c| c.join("agent-harbor"))
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp/agent-harbor"));
        let planned = base.join(format!("{FUSE_MOUNT_PREFIX}{branch_id}"));
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::AgentHarborFsFuse,
            resource_kind: "mount".to_string(),
            planned_name: planned.to_string_lossy().into_owned(),
            idempotency_token: format!("fuse:mount:{branch_id}"),
        }
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        validate_embeddable_branch_id(&plan.branch_id)?;
        // Idempotent (R2): if the branch is already mounted, reuse it.
        if let Some(found) = self
            .inventory(&owner.deployment_id)
            .await?
            .into_iter()
            .find(|r| r.owning_branch_id.as_deref() == Some(plan.branch_id.as_str()))
        {
            return Ok(ResourceHandle {
                kind: ResourceProviderKind::AgentHarborFsFuse,
                resource_kind: "mount".to_string(),
                identity: found.identity,
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            });
        }
        // Ensure the mount point exists (the branch id in the path is the R3
        // identity); the AgentHarborFS FUSE daemon does the actual mount, driven
        // through the privileged daemon in the mount flow. Here we materialize
        // the mount-point directory so the path-based identity is established.
        std::fs::create_dir_all(&plan.planned_name).map_err(|e| {
            Error::provider(format!(
                "failed to create FUSE mount point {}: {e}",
                plan.planned_name
            ))
        })?;
        Ok(ResourceHandle {
            kind: ResourceProviderKind::AgentHarborFsFuse,
            resource_kind: "mount".to_string(),
            identity: plan.planned_name.clone(),
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }

    async fn inventory(&self, _deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        let table = self.read_mount_table();
        Ok(self.mounts_from_table(&table, AH_CACHE_MARKER))
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        // Try the FUSE unmounter first, then a plain umount; either "not
        // mounted" is idempotent success.
        let mut last = self.runner.run("fusermount", &["-u", &target.identity]);
        if !last.success && !is_absent_error(&last.stderr) {
            last = self.runner.run("umount", &[&target.identity]);
        }
        if last.success {
            Ok(DestroyOutcome::Destroyed)
        } else if is_absent_error(&last.stderr) {
            Ok(DestroyOutcome::AlreadyGone)
        } else {
            Err(Error::snapshot_cleanup(format!(
                "fuse unmount {} failed: {}",
                target.identity,
                last.stderr.trim()
            )))
        }
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::super::CommandResult;
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn parses_macos_and_linux_mount_shapes() {
        let macos = "agentharborfs@osxfuse0 on /Users/dev/.cache/agent-harbor/agentharborfs-fuse-b1 (fuse, nodev)\n\
                     /dev/disk1s1 on / (apfs, local)\n";
        let macos_mounts = parse_fuse_mounts(macos, AH_CACHE_MARKER);
        assert_eq!(macos_mounts.len(), 1);
        assert_eq!(
            macos_mounts[0].mount_point,
            "/Users/dev/.cache/agent-harbor/agentharborfs-fuse-b1"
        );
        assert_eq!(macos_mounts[0].owning_branch_id.as_deref(), Some("b1"));

        let linux = "agentharborfs /home/dev/.cache/agent-harbor/agentharborfs-fuse-b2 fuse.agentharborfs rw,nosuid 0 0\n\
                     proc /proc proc rw 0 0\n";
        let linux_mounts = parse_fuse_mounts(linux, AH_CACHE_MARKER);
        assert_eq!(linux_mounts.len(), 1);
        assert_eq!(
            linux_mounts[0].mount_point,
            "/home/dev/.cache/agent-harbor/agentharborfs-fuse-b2"
        );
        assert_eq!(linux_mounts[0].owning_branch_id.as_deref(), Some("b2"));
    }

    #[test]
    fn non_cache_fuse_mounts_are_ignored() {
        let table = "sshfs@ on /mnt/remote (fuse)\n";
        assert!(parse_fuse_mounts(table, AH_CACHE_MARKER).is_empty());
    }

    #[tokio::test]
    async fn destroy_is_idempotent_when_not_mounted() {
        struct NotMounted(Mutex<Vec<Vec<String>>>);
        impl CommandRunner for NotMounted {
            fn run(&self, program: &str, args: &[&str]) -> CommandResult {
                self.0.lock().unwrap().push(
                    std::iter::once(program.to_string())
                        .chain(args.iter().map(|s| s.to_string()))
                        .collect(),
                );
                CommandResult::failure("fusermount: entry for /x not found in /etc/mtab")
            }
        }
        let provider =
            FuseResourceProvider::with_runner(Arc::new(NotMounted(Mutex::new(Vec::new()))));
        let target = DiscoveredResource {
            kind: ResourceProviderKind::AgentHarborFsFuse,
            resource_kind: "mount".to_string(),
            identity: "/x/.cache/agent-harbor/agentharborfs-fuse-b".to_string(),
            owning_branch_id: Some("b".to_string()),
            deployment_id: None,
            lease_id: None,
            lease_expires_at: None,
            creation_time: None,
            teardown_rank: 0,
        };
        assert_eq!(
            provider.destroy(&target).await.expect("idempotent"),
            DestroyOutcome::AlreadyGone
        );
    }
}
