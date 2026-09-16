// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot provider abstractions for Agent Harbor.
//!
//! This crate provides abstractions for different filesystem snapshot technologies
//! (ZFS, Btrfs, etc.) to enable time travel capabilities in the AH system.

// Re-export all types from the traits crate
pub use ah_fs_snapshots_traits::*;
use std::path::Path;

use ah_local_db::{ResourceIntent, ResourceIntentState, ResourceIntentStore};

pub mod fs_snapshots_config;

/// Pure path-allocation + discovery for the reusable test/dev FSKit mount points
/// (Task-Resource-Management M6, FsKit-Resource-Management.md §3.2): unique
/// per-mount paths + a "current mount pointer" file so a leaked phantom livefsd
/// registration at a prior path can never collide with a fresh mount.
pub mod fskit_mount_paths;

/// The substrate-independent resource-provider contract (Task-Resource-Management
/// M2, §5) and the four local provider implementations + their R3 discovery.
pub mod resource_provider;

/// The local reconciler / reaper (Task-Resource-Management M3, §4/§7): the
/// control loop that closes the gap between each resource intent's desired and
/// observed state, with quarantine-not-delete and provider `recover` escalation.
pub mod reconciler;

/// Branch durability + reboot re-establishment (Task-Resource-Management M4,
/// §6/§7): on daemon startup, re-establish ephemeral handles for branches whose
/// durable data persists, and reap intents whose on-disk data is gone. Also the
/// startup + periodic reconcile driver ([`reestablish::spawn_local_reconciler`]).
pub mod reestablish;

/// Cleanup candidates as level-triggered inbox notifications + the unified
/// provider-aware cleanup surface (Task-Resource-Management M5, §6): turns the
/// reaper's candidate set into a condition-mirrored, actionable, multi-select
/// notification, and hosts the shared provider `destroy` paths behind
/// `ah branch rm` and the unified `ah gc`.
pub mod cleanup;

mod agentharborfs;

/// Deadline-bounded execution for operations that touch a live AgentHarborFS mount.
///
/// Anything that resolves a path served by a user-mode filesystem host — even
/// `Path::exists` — blocks forever when that host stops answering. This module
/// turns such a wedge into a prompt, named error instead of an anonymous hang.
pub mod mount_probe;

#[cfg(target_os = "windows")]
pub mod winfsp_host;

/// Cross-process ownership of the shared per-user AgentHarborFS WinFsp mount.
///
/// The mount is shared by every `ah` process on the machine, so its lifetime
/// cannot belong to whichever transient process happened to spawn it. This
/// module implements the shared/exclusive last-user-out protocol that governs
/// it instead.
#[cfg(target_os = "windows")]
pub mod winfsp_mount_lease;

#[cfg(all(feature = "zfs", unix))]
mod zfs;
#[cfg(all(feature = "zfs", not(unix)))]
mod zfs_stub;
/// Cleanup-token derivation/parsing, deliberately outside the unix gate — see
/// the module docs.
#[cfg(feature = "zfs")]
mod zfs_tokens;
/// Write-ahead (R1/R2) allocation orchestration, deliberately outside the unix
/// gate for the same reason as `zfs_tokens` — see the module docs.
#[cfg(feature = "zfs")]
mod zfs_write_ahead;

#[cfg(all(feature = "btrfs", unix))]
mod btrfs;
#[cfg(all(feature = "btrfs", not(unix)))]
mod btrfs_stub;

mod git;

pub use agentharborfs::{AgentHarborFsMode, AgentHarborFsProvider};
/// Single source of truth for whether a Windows interpose session
/// installs the § 5.8 safety-net device map — and therefore whether the
/// provider mounts a WinFsp volume for it to target at all.
///
/// Re-exported because `ah-cli`'s launcher must consult the *same*
/// answer the provider did; two independent reads of the environment is
/// how the provider ended up mounting a volume the launcher never
/// redirected anything to.
#[cfg(target_os = "windows")]
pub use agentharborfs::{ENV_INTERPOSE_SAFETY_NET, windows_interpose_safety_net_enabled};

#[cfg(all(feature = "zfs", unix))]
pub use zfs::{
    ZfsProvider, ZfsRetainedSnapshotPlan, ZfsStartingPointPlan, ZfsWorkspaceAllocationPlan,
};
#[cfg(all(feature = "zfs", not(unix)))]
pub use zfs_stub::{ZfsProvider, ZfsWorkspaceAllocationPlan};
#[cfg(feature = "zfs")]
pub use zfs_tokens::{zfs_cleanup_targets, zfs_workspace_cleanup_token_from_intent};
#[cfg(feature = "zfs")]
pub use zfs_write_ahead::allocate_zfs_after_intent;

#[cfg(all(feature = "btrfs", unix))]
pub use btrfs::BtrfsProvider;
#[cfg(all(feature = "btrfs", not(unix)))]
pub use btrfs_stub::BtrfsProvider;

pub use git::GitProvider;

/// Advance a ZFS intent through exact cleanup and authoritative list-back.
///
/// This lifecycle policy is substrate-independent and remains available when
/// the concrete ZFS provider feature is disabled. Keeping it here lets callers
/// test and enforce confirm-before-terminal behavior without making every
/// consumer compile the privileged ZFS implementation.
pub async fn run_zfs_cleanup_state_machine<C, CF, O, OF>(
    store: &ResourceIntentStore,
    intent: &ResourceIntent,
    cleanup: C,
    confirm_absent: O,
) -> anyhow::Result<()>
where
    C: FnOnce() -> CF,
    CF: std::future::Future<Output = anyhow::Result<()>>,
    O: FnOnce() -> OF,
    OF: std::future::Future<Output = anyhow::Result<bool>>,
{
    if intent.state == ResourceIntentState::Terminated {
        if !confirm_absent().await? {
            anyhow::bail!(
                "terminal ZFS cleanup replay found its exact target present; refusing to reissue deletion"
            );
        }
        return Ok(());
    }
    store.mark_terminating(&intent.id).await?;
    cleanup().await?;
    if !confirm_absent().await? {
        anyhow::bail!(
            "ZFS cleanup completed but exact absence was not confirmed; intent remains terminating"
        );
    }
    store.mark_terminated(&intent.id, true).await?;
    Ok(())
}

/// Auto-detect and return the appropriate provider for a given path.
pub fn provider_for(path: &Path) -> Result<Box<dyn FsSnapshotProvider>> {
    // Validate the path first
    validate_destination_path(path)?;

    // Find the provider with the highest capability score
    let mut best_provider: Option<Box<dyn FsSnapshotProvider>> = None;
    let mut best_score = 0;

    // Check AgentHarborFS provider
    {
        let agentharborfs_provider = AgentHarborFsProvider::new();
        let capabilities = agentharborfs_provider.detect_capabilities(path);
        if capabilities.score > best_score {
            best_score = capabilities.score;
            best_provider = Some(Box::new(agentharborfs_provider));
        }
    }

    // Check ZFS provider if feature is enabled
    #[cfg(feature = "zfs")]
    {
        let zfs_provider = ZfsProvider::new();
        let capabilities = zfs_provider.detect_capabilities(path);
        if capabilities.score > best_score {
            best_score = capabilities.score;
            best_provider = Some(Box::new(zfs_provider));
        }
    }

    // Check Btrfs provider if feature is enabled
    #[cfg(feature = "btrfs")]
    {
        let btrfs_provider = BtrfsProvider::new();
        let capabilities = btrfs_provider.detect_capabilities(path);
        if capabilities.score > best_score {
            best_score = capabilities.score;
            best_provider = Some(Box::new(btrfs_provider));
        }
    }

    // Check Git provider (fallback for portability)
    {
        let git_provider = GitProvider::new();
        let capabilities = git_provider.detect_capabilities(path);
        if capabilities.score > best_score {
            best_score = capabilities.score;
            best_provider = Some(Box::new(git_provider));
        }
    }

    let _ = best_score;
    best_provider.ok_or_else(|| Error::provider("No suitable provider found"))
}

/// Return a specific provider kind for a given path.
///
/// This differs from [`provider_for`] by honoring the requested provider kind
/// even when a "better" provider (higher capability score) is available.
pub fn provider_for_kind(
    path: &Path,
    kind: SnapshotProviderKind,
) -> Result<Box<dyn FsSnapshotProvider>> {
    // Validate the path first
    validate_destination_path(path)?;

    if matches!(kind, SnapshotProviderKind::Auto) {
        return provider_for(path);
    }

    let provider: Box<dyn FsSnapshotProvider> = match kind {
        SnapshotProviderKind::Auto => unreachable!("handled above"),
        SnapshotProviderKind::Zfs => {
            #[cfg(feature = "zfs")]
            {
                Box::new(ZfsProvider::new())
            }
            #[cfg(not(feature = "zfs"))]
            {
                return Err(Error::provider("ZFS provider is not enabled in this build"));
            }
        }
        SnapshotProviderKind::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                Box::new(BtrfsProvider::new())
            }
            #[cfg(not(feature = "btrfs"))]
            {
                return Err(Error::provider(
                    "Btrfs provider is not enabled in this build",
                ));
            }
        }
        SnapshotProviderKind::AgentHarborFs => Box::new(AgentHarborFsProvider::new()),
        SnapshotProviderKind::Git => Box::new(GitProvider::new()),
        SnapshotProviderKind::Disable => {
            return Err(Error::provider("Snapshots are disabled"));
        }
    };

    let caps = provider.detect_capabilities(path);
    if caps.score == 0 {
        let notes = if caps.notes.is_empty() {
            "no capability notes available".to_string()
        } else {
            caps.notes.join("; ")
        };
        return Err(Error::provider(format!(
            "Requested provider {:?} is not available for {}: {}",
            kind,
            path.display(),
            notes
        )));
    }

    Ok(provider)
}

/// Check whether a path resides under an AgentHarborFS FUSE mount point.
///
/// AgentHarborFS FUSE mounts live under `/run/user/<uid>/agentharborfs*` — these are
/// user-owned runtime directories, not system directories. The path pattern is:
///   /run/user/<uid>/agentharborfs-<worktree-suffix>/...
/// or the simpler:
///   /run/user/<uid>/agentharborfs/...
fn is_agentharborfs_runtime_path(path: &Path) -> bool {
    // Expected form: /run/user/<uid>/agentharborfs*[/...]
    let components: Vec<_> = path.components().collect();
    // Need at least: / run user <uid> agentharborfs*
    if components.len() < 5 {
        return false;
    }
    use std::path::Component;
    matches!(
        (&components[0], &components[1], &components[2]),
        (Component::RootDir, Component::Normal(a), Component::Normal(b))
        if a.to_str() == Some("run") && b.to_str() == Some("user")
    ) && components[3]
        .as_os_str()
        .to_str()
        .is_some_and(|s| s.chars().all(|c| c.is_ascii_digit()))
        && components[4]
            .as_os_str()
            .to_str()
            .is_some_and(|s| s.starts_with("agentharborfs"))
}

/// Validate a destination path for workspace creation.
fn validate_destination_path(dest: &Path) -> Result<()> {
    // Check if the destination path can be created as a directory
    if let Some(parent) = dest.parent() {
        if !parent.exists() {
            // Try to create parent directory to validate permissions
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::provider(format!(
                    "Cannot create parent directory {}: {}",
                    parent.display(),
                    e
                ))
            })?;
            // Clean up the test directory
            if parent.exists() && std::fs::read_dir(parent).map_or(true, |mut d| d.next().is_none())
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }

    // Ensure it's not trying to create in system directories.
    // Exception: paths under /run/user/<uid>/agentharborfs* are AgentHarborFS FUSE mount points,
    // which are legitimate user-owned workspace directories — not system directories.
    let invalid_paths = ["/dev", "/proc", "/sys", "/run"];
    for invalid in &invalid_paths {
        if dest.starts_with(invalid) {
            // POSIX shared memory is also commonly used as a fast, user-writable
            // temporary workspace root. It is mounted beneath `/dev` on Linux,
            // but unlike device nodes it is safe for snapshot providers to read
            // and create their normal workspace contents there.
            // https://man7.org/linux/man-pages/man7/shm_overview.7.html
            if *invalid == "/dev" && dest.starts_with("/dev/shm") {
                continue;
            }
            // Allow AgentHarborFS FUSE mount points under /run/user/<uid>/agentharborfs*
            if *invalid == "/run" && is_agentharborfs_runtime_path(dest) {
                continue;
            }
            return Err(Error::provider(format!(
                "Cannot create workspace in system directory: {}",
                dest.display()
            )));
        }
    }

    // Check for other invalid paths
    if dest == Path::new("/") {
        return Err(Error::provider("Cannot create workspace at root directory"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_test_log(test_name: &str, body: &str) -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let log_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-fs-snapshots");
        std::fs::create_dir_all(&log_dir).expect("create snapshot test log directory");
        let log_path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, body).expect("write snapshot test log");
        log_path
    }

    /// Verifies that path validation rejects root and system directories.
    #[test]
    fn test_path_validation() {
        // Valid paths should pass validation
        assert!(validate_destination_path(Path::new("/tmp/test")).is_ok());
        assert!(validate_destination_path(Path::new("./test")).is_ok());
        assert!(validate_destination_path(Path::new("/dev/shm/ah-test")).is_ok());

        // Invalid paths should be rejected
        assert!(validate_destination_path(Path::new("/")).is_err());
        assert!(validate_destination_path(Path::new("/dev/null")).is_err());
        assert!(validate_destination_path(Path::new("/proc/version")).is_err());
        assert!(validate_destination_path(Path::new("/sys/class")).is_err());
        assert!(validate_destination_path(Path::new("/run/lock")).is_err());

        // Non-agentharborfs paths under /run are still rejected
        assert!(validate_destination_path(Path::new("/run/systemd/private")).is_err());

        // AgentHarborFS exemption is tested via is_agentharborfs_runtime_path below.
        // validate_destination_path also validates parent directory existence,
        // so testing it with agentharborfs paths requires a running FUSE mount.
    }

    /// Verifies that is_agentharborfs_runtime_path correctly identifies AgentHarborFS mount paths.
    #[test]
    fn test_is_agentharborfs_runtime_path() {
        // Valid AgentHarborFS paths
        assert!(is_agentharborfs_runtime_path(Path::new(
            "/run/user/1018/agentharborfs-agent-harbor-2-917dc666/workspace"
        )));
        assert!(is_agentharborfs_runtime_path(Path::new(
            "/run/user/1000/agentharborfs/branches"
        )));
        assert!(is_agentharborfs_runtime_path(Path::new(
            "/run/user/0/agentharborfs"
        )));

        // Not AgentHarborFS paths
        assert!(!is_agentharborfs_runtime_path(Path::new("/run/lock")));
        assert!(!is_agentharborfs_runtime_path(Path::new(
            "/run/user/1000/dbus"
        )));
        assert!(!is_agentharborfs_runtime_path(Path::new("/run/systemd")));
        assert!(!is_agentharborfs_runtime_path(Path::new(
            "/tmp/agentharborfs"
        )));
        // Too short (only /run/user/<uid>, missing agentharborfs component)
        assert!(!is_agentharborfs_runtime_path(Path::new("/run/user/1000")));
    }

    /// Verifies that provider selection finds a valid provider for git repos.
    ///
    /// The provider selection will choose the best available provider based on
    /// capability scores. The order of preference is typically:
    /// 1. ZFS (if available on ZFS filesystem)
    /// 2. Btrfs (if available on Btrfs filesystem)
    /// 3. AgentHarborFS
    /// 4. Git (always available as fallback for git repos)
    #[tokio::test]
    async fn test_provider_selection_git_fallback() {
        {
            use ah_fs_snapshots_traits::SnapshotProviderKind;
            use ah_repo::test_helpers::create_git_repo;

            // Create a git repository using the test helpers
            let repo = create_git_repo(None).await.unwrap();

            // Test provider selection - should select the best available provider
            let provider_result = provider_for(&repo.path);
            let provider_diagnostic = match &provider_result {
                Ok(provider) => format!("Ok(kind={:?})", provider.kind()),
                Err(err) => format!("Err({err:#})"),
            };
            let log_path = write_test_log(
                "provider-selection-git-fallback",
                &format!(
                    "repository={}\nprovider_result={provider_diagnostic}\n",
                    repo.path.display()
                ),
            );
            assert!(
                provider_result.is_ok(),
                "Should find a provider for git repository; full log: {}",
                log_path.display()
            );

            let provider = provider_result.unwrap();
            let capabilities = provider.detect_capabilities(&repo.path);

            // The selected provider should be one of the valid providers.
            // Which one is selected depends on the environment (ZFS/Btrfs filesystem,
            // AgentHarborFS daemon running, etc.)
            let valid_providers = [
                SnapshotProviderKind::Zfs,
                SnapshotProviderKind::Btrfs,
                SnapshotProviderKind::AgentHarborFs,
                SnapshotProviderKind::Git,
            ];
            assert!(
                valid_providers.contains(&capabilities.kind),
                "Selected provider {:?} should be one of the valid providers; full log: {}",
                capabilities.kind,
                log_path.display()
            );

            assert!(
                capabilities.score > 0,
                "Selected provider should have positive score; full log: {}",
                log_path.display()
            );
        }
    }

    // Note: tests referencing copy fallback were removed with provider deprecation.
}
