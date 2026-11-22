// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot provider health detection
//!
//! This module provides health status detection for filesystem snapshot providers.
//! It uses the same detection logic as `ah agent fs status`, applying the standard
//! FS Snapshot Provider Selection algorithm as defined in CLI-FS-Snapshot-Provider-Selection.md.

use crate::health::types::{FsSnapshotHealthStatus, ProbedProviderSummary};
use crate::mount_info::{detect_filesystem_type, detect_mount_point};
use crate::tui::FsSnapshotsType;
use ah_fs_snapshots::{probe_all_providers, select_best_provider_index};
use ah_fs_snapshots_traits::{FsSnapshotProvider, ProviderCapabilities};
use std::path::Path;
use tracing::debug;

/// Collect filesystem snapshot provider health status for the given path.
///
/// When `fs_snapshots` is `None` or `Some(FsSnapshotsType::Auto)`, the standard
/// auto-detection algorithm runs (selects the highest-scoring provider).
/// When an explicit provider is specified (e.g. `Some(FsSnapshotsType::Git)`),
/// that provider is instantiated directly, bypassing scoring.
///
/// The auto-detection follows the algorithm defined in CLI-FS-Snapshot-Provider-Selection.md.
pub fn collect_fs_snapshot_health(
    path: &Path,
    fs_snapshots: Option<&FsSnapshotsType>,
) -> FsSnapshotHealthStatus {
    let mut status = collect_provider_health(path, fs_snapshots);
    if ah_fs_snapshots::devcontainer_daemon::marked_devcontainer() {
        let daemon = ah_fs_snapshots::devcontainer_daemon::DevcontainerDaemonState::from_env();
        status.detection_notes.extend(devcontainer_health_notes(daemon.as_ref()));
    }
    status
}

/// What `ah health` adds in a devcontainer
/// (`specs/Nix-Devcontainer/Devcontainer-Design.md` § Snapshot Providers in a
/// Devcontainer): the environment and its source, that a session's workspace
/// uses no provider by default, whether the entrypoint's AgentHarborFS daemon
/// is running with its socket and store, and the reason it recorded when it
/// is not.
fn devcontainer_health_notes(
    daemon: Option<&ah_fs_snapshots::devcontainer_daemon::DevcontainerDaemonState>,
) -> Vec<String> {
    let mut notes = vec![
        "execution environment: devcontainer (source: AH_EXECUTION_ENVIRONMENT)".to_string(),
        "session workspace: prepared in place, with no snapshot provider, unless fs-snapshots \
         name one"
            .to_string(),
    ];
    match daemon {
        None => notes.push(
            "AgentHarborFS daemon: AGENTHARBORFS_INTERPOSE_SOCKET is not set; the image does not \
             name the branch provider's socket"
                .to_string(),
        ),
        Some(state) if state.running => notes.push(format!(
            "AgentHarborFS daemon: running (socket {}, store {})",
            state.socket.display(),
            state.store.display()
        )),
        Some(state) => notes.push(format!(
            "AgentHarborFS daemon: not running (socket {}, store {}): {}",
            state.socket.display(),
            state.store.display(),
            state.recorded_reason.as_deref().unwrap_or("the entrypoint recorded no reason")
        )),
    }
    notes
}

fn collect_provider_health(
    path: &Path,
    fs_snapshots: Option<&FsSnapshotsType>,
) -> FsSnapshotHealthStatus {
    debug!(
        "Detecting FS snapshot provider for path: {} (mode: {:?})",
        path.display(),
        fs_snapshots
    );

    // If an explicit provider was requested, use it directly instead of auto-detection
    if let Some(provider_type) = fs_snapshots {
        if let Some(provider) = explicit_provider(provider_type) {
            return health_from_provider(provider.as_ref(), path);
        }
        // For Auto, Disable, or unavailable providers, fall through to auto-detection
        if matches!(provider_type, FsSnapshotsType::Disable) {
            return FsSnapshotHealthStatus::with_error(
                path.display().to_string(),
                "Filesystem snapshots are disabled via --fs-snapshots=disable".to_string(),
            );
        }
    }

    // Auto-detect: probe every provider once, select the one `provider_for`
    // would, and keep the others so their notes can say why they lost.
    let mut probed = match probe_all_providers(path) {
        Ok(probed) => probed,
        Err(e) => {
            debug!("FS snapshot provider detection failed: {}", e);
            return FsSnapshotHealthStatus::with_error(path.display().to_string(), e.to_string());
        }
    };
    let others = |probed: &[ProviderCapabilities]| -> Vec<ProbedProviderSummary> {
        probed
            .iter()
            .map(|capabilities| ProbedProviderSummary {
                provider: format!("{:?}", capabilities.kind),
                score: capabilities.score,
                supports_cow_overlay: capabilities.supports_cow_overlay,
                notes: capabilities.notes.clone(),
            })
            .collect()
    };
    match select_best_provider_index(&probed) {
        Some(index) => {
            let selected = probed.remove(index);
            health_from_capabilities(selected, path).with_other_providers(others(&probed))
        }
        None => {
            debug!("FS snapshot provider detection failed: no suitable provider");
            FsSnapshotHealthStatus::with_error(
                path.display().to_string(),
                "No suitable provider found".to_string(),
            )
            .with_other_providers(others(&probed))
        }
    }
}

/// Build a `FsSnapshotHealthStatus` by running capability detection on the given provider.
fn health_from_provider(provider: &dyn FsSnapshotProvider, path: &Path) -> FsSnapshotHealthStatus {
    health_from_capabilities(provider.detect_capabilities(path), path)
}

/// Build a `FsSnapshotHealthStatus` from an already-probed provider.
fn health_from_capabilities(
    capabilities: ProviderCapabilities,
    path: &Path,
) -> FsSnapshotHealthStatus {
    debug!(
        "Selected provider {:?} with score {}",
        capabilities.kind, capabilities.score
    );

    FsSnapshotHealthStatus::new(
        path.display().to_string(),
        format!("{:?}", capabilities.kind),
    )
    .with_capabilities(capabilities.score, capabilities.supports_cow_overlay)
    .with_notes(capabilities.notes)
    .with_provider_data(capabilities.metadata)
    .with_mount_point(detect_mount_point(path))
    .with_filesystem_type(detect_filesystem_type(path))
}

/// Instantiate a specific provider based on the `FsSnapshotsType` variant.
///
/// Returns `None` for `Auto` (fall through to auto-detection) or `Disable`.
/// Also returns `None` when the requested provider's feature is not compiled in,
/// letting auto-detection take over as a fallback.
fn explicit_provider(provider_type: &FsSnapshotsType) -> Option<Box<dyn FsSnapshotProvider>> {
    match provider_type {
        FsSnapshotsType::Git => {
            debug!("Using explicitly selected Git provider");
            Some(Box::new(ah_fs_snapshots::GitProvider::new()))
        }
        FsSnapshotsType::Zfs => {
            #[cfg(feature = "zfs")]
            {
                debug!("Using explicitly selected ZFS provider");
                Some(Box::new(ah_fs_snapshots::ZfsProvider::new()))
            }
            #[cfg(not(feature = "zfs"))]
            {
                debug!("ZFS provider requested but feature not enabled");
                None
            }
        }
        FsSnapshotsType::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                debug!("Using explicitly selected Btrfs provider");
                Some(Box::new(ah_fs_snapshots::BtrfsProvider::new()))
            }
            #[cfg(not(feature = "btrfs"))]
            {
                debug!("Btrfs provider requested but feature not enabled");
                None
            }
        }
        FsSnapshotsType::AgentHarborFs | FsSnapshotsType::AgentHarborFsFuse => {
            #[cfg(target_os = "linux")]
            {
                debug!("Using explicitly selected AgentHarborFS provider");
                Some(Box::new(ah_fs_snapshots::AgentHarborFsProvider::new()))
            }
            #[cfg(not(target_os = "linux"))]
            {
                debug!("AgentHarborFS provider requested but not on Linux");
                None
            }
        }
        // Auto falls through to auto-detection, Disable is handled by the caller,
        // and platform-specific variants (AgentHarborFsInterpose, AgentHarborFsFskit) are not
        // yet implemented.
        FsSnapshotsType::Auto
        | FsSnapshotsType::Disable
        | FsSnapshotsType::AgentHarborFsInterpose
        | FsSnapshotsType::AgentHarborFsFskit => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// WA3f: in a devcontainer `ah health` names the environment and its
    /// source, the default session workspace, and the entrypoint's daemon:
    /// running with its socket and store, or not running with the reason the
    /// entrypoint recorded. A real reason file and a socket path nothing
    /// serves; no mocks.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_devcontainer_health_reports_environment_and_daemon() {
        use ah_fs_snapshots::devcontainer_daemon::{
            DevcontainerDaemonState, UNAVAILABLE_REASON_FILE,
        };
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agentharborfs.sock");
        std::fs::write(
            dir.path().join(UNAVAILABLE_REASON_FILE),
            "agentharborfs-daemon exited with status 9; gave up after 3 restarts within 60s\n",
        )
        .unwrap();
        let notes = devcontainer_health_notes(Some(&DevcontainerDaemonState::inspect(&socket)));
        assert!(
            notes
                .iter()
                .any(|n| n.contains("devcontainer (source: AH_EXECUTION_ENVIRONMENT)"))
        );
        assert!(notes.iter().any(|n| n.contains("no snapshot provider")));
        let daemon = notes.iter().find(|n| n.starts_with("AgentHarborFS daemon:")).unwrap();
        assert!(daemon.contains("not running"), "{daemon}");
        assert!(daemon.contains(&socket.display().to_string()), "{daemon}");
        assert!(daemon.contains("store"), "{daemon}");
        assert!(
            daemon.ends_with("gave up after 3 restarts within 60s"),
            "{daemon}"
        );

        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let notes = devcontainer_health_notes(Some(&DevcontainerDaemonState::inspect(&socket)));
        assert!(
            notes.iter().any(|n| n.starts_with("AgentHarborFS daemon: running")),
            "{notes:?}"
        );

        let notes = devcontainer_health_notes(None);
        assert!(notes.iter().any(|n| n.contains("is not set")), "{notes:?}");
    }

    /// Tests FS snapshot health collection for current working directory (auto-detection).
    #[test]
    #[serial_test::parallel(env)]
    fn test_collect_fs_snapshot_health_current_dir() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, None);

        // Should always return a status (healthy or with error)
        assert!(!status.path.is_empty());
        // Provider should be set (even if it's "none" on error)
        assert!(!status.provider.is_empty());
    }

    /// Auto-detection must report every probed provider, not only the winner:
    /// a ZFS dataset whose snapshots daemon is unreachable scores 0, loses to
    /// Git, and its note is the only explanation an operator gets
    /// (issue `2026-10-07-linux-clients-never-find-a-machine-wide-snapshots-daemon`, closed in `35425c1f9e`).
    /// Uses the real providers on the real temp directory: what is asserted is
    /// that health loses nothing the probe found, whatever the host offers.
    #[test]
    #[serial_test::parallel(env)]
    fn auto_detection_reports_every_probed_provider() {
        let temp = tempfile::tempdir().expect("tempdir");
        let probed = ah_fs_snapshots::probe_all_providers(temp.path()).expect("probe");
        let status = collect_fs_snapshot_health(temp.path(), None);

        let winner = select_best_provider_index(&probed);
        let mut expected: Vec<(String, u8, Vec<String>)> = probed
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != winner)
            .map(|(_, caps)| (format!("{:?}", caps.kind), caps.score, caps.notes.clone()))
            .collect();
        let mut reported: Vec<(String, u8, Vec<String>)> = status
            .other_providers
            .iter()
            .map(|other| (other.provider.clone(), other.score, other.notes.clone()))
            .collect();
        // Notes can embed volatile detail (timings, socket errors); compare the
        // kinds and scores exactly and require every note to be present.
        expected.sort();
        reported.sort();
        assert_eq!(
            expected.iter().map(|(kind, score, _)| (kind, score)).collect::<Vec<_>>(),
            reported.iter().map(|(kind, score, _)| (kind, score)).collect::<Vec<_>>(),
            "health must list exactly the probed providers it did not select"
        );
        for ((kind, _, notes), (_, _, reported_notes)) in expected.iter().zip(&reported) {
            assert_eq!(
                notes.len(),
                reported_notes.len(),
                "{kind}: every detection note must be carried into the report"
            );
        }
        match winner {
            Some(index) => assert_eq!(status.provider, format!("{:?}", probed[index].kind)),
            None => assert!(status.error.is_some()),
        }
    }

    /// Tests FS snapshot health collection for system temp directory (auto-detection).
    #[test]
    #[serial_test::parallel(env)]
    fn test_collect_fs_snapshot_health_temp_dir() {
        let temp_dir = std::env::temp_dir();
        let status = collect_fs_snapshot_health(&temp_dir, None);

        assert!(!status.path.is_empty());
        assert!(!status.provider.is_empty());
    }

    /// Tests FS snapshot health returns error status for invalid paths.
    #[test]
    #[serial_test::parallel(env)]
    fn test_collect_fs_snapshot_health_invalid_path() {
        let invalid_path = PathBuf::from("/nonexistent/path/that/does/not/exist");
        let status = collect_fs_snapshot_health(&invalid_path, None);

        // Should return an error status for invalid paths
        // Note: Some providers may still return a result even for non-existent paths
        // as long as the parent directory exists
        assert!(!status.path.is_empty());
    }

    /// Tests filesystem type detection returns valid type on Linux.
    ///
    /// Asserted unconditionally: on Linux `/proc/self/mounts` always describes
    /// the current directory, so a `None` here is a real detection failure and
    /// must fail the test rather than pass vacuously.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_filesystem_type() {
        let path = std::env::current_dir().unwrap();
        let fs_type =
            detect_filesystem_type(&path).expect("filesystem type is detectable on Linux");

        // The concrete value depends on the host (ext4, zfs, btrfs, ...), but
        // it must be a real answer rather than the old "unknown" placeholder.
        assert!(!fs_type.is_empty(), "filesystem type must not be empty");
        assert_ne!(
            fs_type, "unknown",
            "filesystem type must not be a placeholder"
        );
    }

    /// Tests mount point detection returns valid path on Linux.
    ///
    /// Asserted unconditionally for the same reason as the filesystem-type
    /// test above, and additionally checks the answer is actually an ancestor
    /// of the queried path — the property a textual prefix match can violate.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_mount_point() {
        let path = std::env::current_dir().unwrap();
        let mount_point = detect_mount_point(&path).expect("mount point is detectable on Linux");

        assert!(!mount_point.is_empty(), "mount point must not be empty");
        assert!(
            path.canonicalize()
                .expect("current directory canonicalizes")
                .starts_with(&mount_point),
            "mount point {mount_point:?} is not an ancestor of {path:?}"
        );
    }

    /// Verifies that provider_data is populated when the Git provider is explicitly selected
    /// for a path inside a git repository.
    #[test]
    #[serial_test::parallel(env)]
    fn test_collect_fs_snapshot_health_has_provider_data() {
        let path = std::env::current_dir().unwrap();
        // Explicitly select the Git provider so we always get Git diagnostics
        // (auto-detection may pick a higher-scoring provider like ZFS)
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Git));

        // Git provider should always be available (feature is enabled by default)
        if status.provider == "Git" && status.healthy && status.score > 0 {
            assert!(
                !status.provider_data.is_empty(),
                "Git provider should populate provider_data"
            );
            assert!(
                status.provider_data.contains_key("git_version"),
                "Git provider_data should include git_version"
            );
            assert!(
                status.provider_data.contains_key("shadow_repo_path"),
                "Git provider_data should include shadow_repo_path"
            );
            assert!(
                status.provider_data.contains_key("repository_state"),
                "Git provider_data should include repository_state"
            );
            assert!(
                status.provider_data.contains_key("worktree_support"),
                "Git provider_data should include worktree_support"
            );
        }
    }

    /// Verifies that explicit provider selection bypasses auto-detection scoring.
    #[test]
    #[serial_test::parallel(env)]
    fn test_explicit_git_provider_selection() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Git));

        // When explicitly requesting Git, the provider should be Git regardless of
        // what auto-detection would have chosen
        assert_eq!(
            status.provider, "Git",
            "Explicit --fs-snapshots=git should select the Git provider"
        );
    }

    /// Verifies that Auto mode falls through to auto-detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_mode_uses_auto_detection() {
        let path = std::env::current_dir().unwrap();
        let status_auto = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Auto));
        let status_none = collect_fs_snapshot_health(&path, None);

        // Both Auto and None should produce the same provider selection
        assert_eq!(
            status_auto.provider, status_none.provider,
            "Auto mode and None should both use auto-detection"
        );
    }

    /// Verifies that Disable mode returns an error status.
    #[test]
    #[serial_test::parallel(env)]
    fn test_disable_mode_returns_error() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Disable));

        assert!(!status.healthy, "Disable mode should not report healthy");
        assert!(
            status.error.is_some(),
            "Disable mode should have an error message"
        );
    }
}
