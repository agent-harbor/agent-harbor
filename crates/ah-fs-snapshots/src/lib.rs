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

/// The leak GC (`specs/Task-Resource-Management.md` § "Owner death and the
/// leak GC"): the per-user owner registry, the bounded retention policy for
/// Agent Harbor ZFS objects whose owner is provably dead, and the sweep the
/// `ah` daemon runs periodically and `ah health` reports from.
#[cfg(unix)]
pub mod leak_gc;

mod agentharborfs;

/// The paths through which each provider exposes copies other than a hosted
/// session's own branch, hidden from that session (WA3b).
pub mod hosted_private_paths;
pub use hosted_private_paths::hosted_private_paths;

/// The devcontainer's AgentHarborFS daemon as the image entrypoint leaves it:
/// its socket, store and the reason it is not running
/// (`specs/Nix-Devcontainer/Devcontainer-Design.md`, item 5).
pub mod devcontainer_daemon;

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

/// Where this crate asks the snapshots daemon to place an interpose session's
/// socket and runtime directory, and an on-demand FUSE mount point: beneath
/// the caller's per-user root, which the daemon names (`ResolveUserRoot`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use agentharborfs::interpose_session_hints;
#[cfg(target_os = "linux")]
pub use agentharborfs::on_demand_fuse_mount_point;
pub use agentharborfs::{
    AgentHarborFsMode, AgentHarborFsProvider, fskit_unavailable_reason, is_interpose_snapshot,
};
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
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use agentharborfs::{
    delete_interpose_branch, interpose_branch_is_served, release_interpose_session_if_empty,
};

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

/// Probe every provider compiled into this build, in selection order, with
/// the platform's `auto` policy applied ([`apply_auto_policy`]).
///
/// Selection order matters: [`provider_for`] keeps the first provider on a
/// score tie, so this list is the tie-break precedence of
/// `specs/CLI-FS-Snapshot-Provider-Selection.md` § Selection: ZFS, then
/// Btrfs, then AgentHarborFS, then Git (WA3b Q3).
fn probe_providers(path: &Path) -> Vec<(Box<dyn FsSnapshotProvider>, ProviderCapabilities)> {
    let mut probed: Vec<(Box<dyn FsSnapshotProvider>, ProviderCapabilities)> = Vec::new();

    #[cfg(feature = "zfs")]
    {
        let provider = ZfsProvider::new();
        let capabilities = provider.detect_capabilities(path);
        probed.push((Box::new(provider), capabilities));
    }

    #[cfg(feature = "btrfs")]
    {
        let provider = BtrfsProvider::new();
        let capabilities = provider.detect_capabilities(path);
        probed.push((Box::new(provider), capabilities));
    }

    {
        let provider = AgentHarborFsProvider::new();
        let capabilities = provider.detect_capabilities(path);
        probed.push((Box::new(provider), capabilities));
    }

    // Git is the portability fallback and is always available.
    {
        let provider = GitProvider::new();
        let capabilities = provider.detect_capabilities(path);
        probed.push((Box::new(provider), capabilities));
    }

    let mut capabilities: Vec<ProviderCapabilities> =
        probed.iter().map(|(_, caps)| caps.clone()).collect();
    apply_auto_policy(AutoPolicyPlatform::current(), &mut capabilities);
    for ((_, caps), adjusted) in probed.iter_mut().zip(capabilities) {
        *caps = adjusted;
    }
    probed
}

/// The platform whose `auto` policy [`apply_auto_policy`] applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoPolicyPlatform {
    /// macOS.
    MacOs,
    /// Every other platform.
    Other,
}

impl AutoPolicyPlatform {
    /// The platform this build runs on.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// The note on a macOS ZFS probe that `auto` passes over.
const MACOS_ZFS_OPT_IN_NOTE: &str =
    "ZFS on macOS is used only when named (--fs-snapshots zfs); auto never selects it";

/// Apply the platform's `auto` policy to the probed `capabilities`: on
/// macOS ZFS is used only by explicit opt-in, so `auto` scores it 0 there
/// and says why (WA3b Q2, `specs/Workspace-Repositories.md` § Providers by
/// platform). Explicit selection (`provider_for_kind`) is unaffected.
pub fn apply_auto_policy(platform: AutoPolicyPlatform, capabilities: &mut [ProviderCapabilities]) {
    if platform != AutoPolicyPlatform::MacOs {
        return;
    }
    for caps in capabilities.iter_mut().filter(|caps| caps.kind == SnapshotProviderKind::Zfs) {
        if caps.score > 0 {
            caps.score = 0;
            caps.notes.push(MACOS_ZFS_OPT_IN_NOTE.to_string());
        }
    }
}

/// Report the capabilities of every provider compiled into this build.
///
/// [`provider_for`] returns only the winner and discards everything else,
/// including the losing providers' `notes`. Those notes are exactly what an
/// operator needs when the selection is surprising: a ZFS dataset that the
/// snapshots daemon refuses to manage scores 0 and loses to Git, and without
/// this function the only thing the CLI can report is "Git", with no hint that
/// ZFS was found at all. Returned in selection order.
pub fn probe_all_providers(path: &Path) -> Result<Vec<ProviderCapabilities>> {
    validate_destination_path(path)?;
    Ok(probe_providers(path)
        .into_iter()
        .map(|(_, capabilities)| capabilities)
        .collect())
}

/// Index of the provider [`provider_for`] would choose from the output of
/// [`probe_all_providers`], or `None` when no provider is usable.
///
/// For reports that show every probed provider (e.g. `ah health`): they can
/// probe once and still name exactly the winner `provider_for` would pick.
pub fn select_best_provider_index(capabilities: &[ProviderCapabilities]) -> Option<usize> {
    select_best_index(capabilities)
}

/// Index of the winning provider in `capabilities`, or `None` when no provider
/// is usable.
///
/// The selection rule, split out from [`provider_for`] so it can be tested
/// directly: the real providers' scores depend on the host (AgentHarborFS
/// always scores at least 5 on Linux, for instance), so driving this through
/// `provider_for` cannot reach the "everything is unusable" case.
///
/// - A score of 0 means "unusable here" and can never win, not even when it is
///   the only provider probed.
/// - Otherwise the highest score wins, and a tie keeps the earlier provider,
///   making the probe order the tie-break precedence.
fn select_best_index(capabilities: &[ProviderCapabilities]) -> Option<usize> {
    let mut best: Option<(usize, u8)> = None;
    for (index, caps) in capabilities.iter().enumerate() {
        let is_better = match best {
            None => caps.score > 0,
            // Strictly greater, so the earlier provider keeps a tie.
            Some((_, best_score)) => caps.score > best_score,
        };
        if is_better {
            best = Some((index, caps.score));
        }
    }
    best.map(|(index, _)| index)
}

/// Auto-detect and return the appropriate provider for a given path.
pub fn provider_for(path: &Path) -> Result<Box<dyn FsSnapshotProvider>> {
    // Validate the path first
    validate_destination_path(path)?;

    let mut probed = probe_providers(path);
    let capabilities: Vec<ProviderCapabilities> =
        probed.iter().map(|(_, caps)| caps.clone()).collect();

    match select_best_index(&capabilities) {
        Some(index) => Ok(probed.swap_remove(index).0),
        None => Err(Error::provider("No suitable provider found")),
    }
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
    use std::path::{Path, PathBuf};

    /// WA3b: a hosted session's private paths, per provider kind
    /// (`specs/Workspace-Repositories.md` § "What a narrowed selection
    /// guarantees", the hosted bullet). For a kernel-transport root
    /// `<mount>/branches/<id>/<rel>` they are `<mount>/branches`,
    /// `<mount>/snapshots`, `<mount>/.agentharborfs` and
    /// `<mount>/branches/<id>/.agentharborfs/control`; for an interpose
    /// instance the daemon's runtime directory (its backstore root and
    /// unbound endpoint) and its scoped endpoints; ZFS and Btrfs give their
    /// snapshot directories and the rest of the clone. The session's own
    /// root is never among them, and Git gives none.
    #[test]
    fn wa3b_agentharborfs_private_paths_cover_control_and_snapshots() {
        let afs = SnapshotProviderKind::AgentHarborFs;
        let mount = Path::new("/run/user/1/agentharborfs/m");
        let root = mount.join("branches/b7/work/ws");
        let paths = hosted_private_paths(&afs, Path::new("/base/ws"), &root, None);
        assert_eq!(
            paths,
            vec![
                mount.join("branches"),
                mount.join("snapshots"),
                mount.join(".agentharborfs"),
                mount.join("branches/b7/.agentharborfs/control"),
            ]
        );
        assert!(!paths.contains(&root));

        // Interpose: the instance is at the baseline's own path; what is
        // hidden is the daemon's, never that path.
        let runtime = Path::new("/run/user/1/ah-interpose/r1");
        let endpoint = runtime.join("agentharborfs.sock");
        let baseline = Path::new("/srv/roots/b1");
        let paths = hosted_private_paths(&afs, baseline, baseline, Some(&endpoint));
        assert!(paths.contains(&runtime.to_path_buf()), "{paths:?}");
        let scoped = agentharborfs_daemon::daemon::scoped_endpoint_dir_for(&endpoint);
        assert!(
            paths.iter().any(|hidden| scoped.starts_with(hidden)),
            "the scoped endpoints {} are covered: {paths:?}",
            scoped.display()
        );
        assert!(!paths.iter().any(|hidden| hidden == baseline), "{paths:?}");
        // A long socket path puts the scoped endpoints under /tmp; they are
        // hidden too.
        let deep = Path::new("/tmp").join("d".repeat(80)).join("agentharborfs.sock");
        let paths = hosted_private_paths(&afs, baseline, baseline, Some(&deep));
        let scoped = agentharborfs_daemon::daemon::scoped_endpoint_dir_for(&deep);
        assert!(
            paths.iter().any(|hidden| scoped.starts_with(hidden)),
            "{paths:?}"
        );

        // ZFS: the baseline dataset's snapshots and the rest of the clone.
        let mounted = vec![
            ("pool/ds".to_string(), PathBuf::from("/pool/ds")),
            (
                "pool/ds-ah_c1".to_string(),
                PathBuf::from("/tmp/ah-zfs-clones/c1"),
            ),
        ];
        let clone_root = Path::new("/tmp/ah-zfs-clones/c1/roots/b1");
        assert_eq!(
            hosted_private_paths::zfs_private_paths(
                Path::new("/pool/ds/roots/b1"),
                clone_root,
                &mounted
            ),
            vec![
                PathBuf::from("/pool/ds/.zfs/snapshot"),
                PathBuf::from("/tmp/ah-zfs-clones/c1")
            ]
        );
        // Btrfs: the directory of the snapshot and branch subvolumes.
        assert_eq!(
            hosted_private_paths(
                &SnapshotProviderKind::Btrfs,
                Path::new("/mnt/btrfs/roots/b1"),
                Path::new("/mnt/btrfs/roots/ah_branch_7"),
                None
            ),
            vec![PathBuf::from("/mnt/btrfs/roots")]
        );
        // Git gives none.
        assert!(
            hosted_private_paths(&SnapshotProviderKind::Git, baseline, baseline, None).is_empty()
        );
    }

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

    /// Build a capability record with just the fields selection cares about.
    fn caps(kind: SnapshotProviderKind, score: u8) -> ProviderCapabilities {
        ProviderCapabilities {
            kind,
            score,
            supports_cow_overlay: false,
            notes: vec!["synthetic".to_string()],
            metadata: std::collections::HashMap::new(),
        }
    }

    /// A score of 0 means "unusable here". When every provider scores 0 there is
    /// no winner, and selection must report that rather than handing back a
    /// provider that cannot work.
    ///
    /// This cannot be driven through `provider_for` on a real host: on Linux the
    /// AgentHarborFS provider always scores at least 5, so the all-zero case is
    /// unreachable there and a test written against the public API passes no
    /// matter what the selection rule does.
    #[test]
    fn selection_rejects_an_all_unusable_provider_set() {
        let probed = vec![
            caps(SnapshotProviderKind::AgentHarborFs, 0),
            caps(SnapshotProviderKind::Zfs, 0),
            caps(SnapshotProviderKind::Git, 0),
        ];
        assert_eq!(
            select_best_index(&probed),
            None,
            "a set of unusable providers must not produce a winner"
        );
    }

    /// A single zero-scoring provider is still no winner.
    #[test]
    fn selection_rejects_a_lone_zero_scoring_provider() {
        let probed = vec![caps(SnapshotProviderKind::Git, 0)];
        assert_eq!(select_best_index(&probed), None);
    }

    /// The highest score wins regardless of probe position.
    #[test]
    fn selection_picks_the_highest_score() {
        let probed = vec![
            caps(SnapshotProviderKind::AgentHarborFs, 5),
            caps(SnapshotProviderKind::Zfs, 90),
            caps(SnapshotProviderKind::Git, 10),
        ];
        assert_eq!(select_best_index(&probed), Some(1));
    }

    /// A tie keeps the earlier provider, so the probe order is the documented
    /// tie-break precedence (ZFS, Btrfs, AgentHarborFS, Git).
    #[test]
    fn selection_keeps_the_earlier_provider_on_a_tie() {
        let probed = vec![
            caps(SnapshotProviderKind::AgentHarborFs, 80),
            caps(SnapshotProviderKind::Zfs, 80),
        ];
        assert_eq!(select_best_index(&probed), Some(0));
    }

    /// WA3b Q3: the probe order is the spec's tie order, ZFS, then Btrfs,
    /// then AgentHarborFS, then Git (`specs/CLI-FS-Snapshot-Provider-Selection.md`
    /// § Selection), restricted to the providers this build compiles in, and
    /// a tie keeps the earlier one: with Btrfs and AgentHarborFS both at 80,
    /// Btrfs wins. Red before: AgentHarborFS was probed first.
    #[test]
    fn wa3b_provider_probe_order_is_zfs_btrfs_agentharborfs_git() {
        let dir = tempfile::tempdir().expect("probe directory");
        let kinds: Vec<SnapshotProviderKind> = probe_all_providers(dir.path())
            .expect("probe a temporary directory")
            .into_iter()
            .map(|caps| caps.kind)
            .collect();
        let mut expected = Vec::new();
        if cfg!(feature = "zfs") {
            expected.push(SnapshotProviderKind::Zfs);
        }
        if cfg!(feature = "btrfs") {
            expected.push(SnapshotProviderKind::Btrfs);
        }
        expected.push(SnapshotProviderKind::AgentHarborFs);
        expected.push(SnapshotProviderKind::Git);
        assert_eq!(kinds, expected, "probe order");

        let tie = vec![
            caps(SnapshotProviderKind::Btrfs, 80),
            caps(SnapshotProviderKind::AgentHarborFs, 80),
        ];
        assert_eq!(
            select_best_provider_index(&tie),
            Some(0),
            "Btrfs keeps the tie"
        );
    }

    /// WA3b Q2: on macOS ZFS is used only when named. `auto` never selects
    /// it, even where it scores highest, and the report says why; on other
    /// platforms the score stands. `provider_for_kind(Zfs)` never applies
    /// the policy. Red before: nothing lowered ZFS's score on macOS.
    #[test]
    fn wa3b_macos_auto_never_selects_zfs() {
        let probed = || {
            vec![
                caps(SnapshotProviderKind::Zfs, 90),
                caps(SnapshotProviderKind::AgentHarborFs, 80),
                caps(SnapshotProviderKind::Git, 10),
            ]
        };
        let mut on_macos = probed();
        apply_auto_policy(AutoPolicyPlatform::MacOs, &mut on_macos);
        assert_eq!(on_macos[0].score, 0, "ZFS is unusable for auto on macOS");
        assert!(
            on_macos[0].notes.iter().any(|note| note.contains("--fs-snapshots zfs")),
            "the report names the opt-in: {:?}",
            on_macos[0].notes
        );
        assert_eq!(select_best_index(&on_macos), Some(1), "AgentHarborFS wins");

        let mut elsewhere = probed();
        apply_auto_policy(AutoPolicyPlatform::Other, &mut elsewhere);
        assert_eq!(select_best_index(&elsewhere), Some(0), "ZFS wins elsewhere");

        // Named, ZFS is never refused by the `auto` policy: the provider is
        // returned, or refused for its own reason (no dataset, no daemon
        // on this host), never for being opted out of.
        #[cfg(feature = "zfs")]
        {
            let dir = tempfile::tempdir().expect("probe directory");
            match provider_for_kind(dir.path(), SnapshotProviderKind::Zfs) {
                Ok(provider) => assert_eq!(provider.kind(), SnapshotProviderKind::Zfs),
                Err(err) => assert!(
                    !err.to_string().contains(MACOS_ZFS_OPT_IN_NOTE),
                    "named ZFS refused by the auto policy: {err}"
                ),
            }
        }
    }

    /// A usable provider wins even when it is probed after unusable ones.
    #[test]
    fn selection_skips_unusable_providers_to_reach_a_usable_one() {
        let probed = vec![
            caps(SnapshotProviderKind::AgentHarborFs, 0),
            caps(SnapshotProviderKind::Zfs, 0),
            caps(SnapshotProviderKind::Git, 10),
        ];
        assert_eq!(select_best_index(&probed), Some(2));
    }

    /// Verifies that path validation rejects root and system directories.
    #[test]
    fn test_path_validation() {
        // Valid paths should pass validation
        assert!(validate_destination_path(Path::new("/tmp/test")).is_ok());
        assert!(validate_destination_path(Path::new("./test")).is_ok());
        // `/dev/shm` exists on Linux only (macOS has none), and the function
        // requires the destination's parent to exist.
        #[cfg(target_os = "linux")]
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
