// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The paths through which a provider exposes copies other than a hosted
//! session's own branch (WA3b).
//!
//! `specs/Workspace-Repositories.md` § "What a narrowed selection
//! guarantees", the hosted bullet: a hosted (`enforced`) session's hidden
//! paths cover every copy of the workspace other than its own instance, so
//! an excluded repository cannot be read through a snapshot, a sibling
//! instance or a provider's control plane. Each provider exposes them in
//! its own places, so there is one function per provider kind here, beside
//! the providers that create them, and session subsets (which have no
//! provider code) ask for them by kind:
//!
//! - **ZFS**: the baseline dataset's `.zfs/snapshot` directory, and the
//!   instance clone's mountpoint (a clone holds the whole dataset the
//!   baseline was captured from, not only the baseline's directory).
//! - **Btrfs**: the directory the provider makes snapshot and branch
//!   subvolumes in, beside the source (`ah_session_snapshot_*`,
//!   `ah_branch_*`).
//! - **AgentHarborFS kernel transports** (FUSE, FSKit, WinFsp; F2):
//!   `branches/` (with its `<id>@<drive>` views), `snapshots/`, the mount's
//!   `.agentharborfs/` control plane, and the session's own branch's
//!   `.agentharborfs/control` (until WA3n exposes the session's own).
//! - **AgentHarborFS interpose** (A2-c): the daemon's runtime directory (its
//!   unbound endpoint and its backstore root) and the directory of its
//!   scoped endpoints. The session's own scoped endpoint is created when the
//!   session is launched (`branch.endpoint`); the launcher that hands it to
//!   the session keeps it reachable below the hidden directory, as a
//!   session's own root stays reachable below a hidden ancestor.
//!
//! The session's own root (`exec_path`) is never among the paths; it stays
//! reachable below any of them.

use std::path::{Path, PathBuf};

use ah_domain_types::fs_snapshots::SnapshotProviderKind;

/// The private paths of a hosted session whose instance is the branch at
/// `exec_path`, made by provider `kind` from a snapshot of `baseline_root`.
/// `interpose_endpoint` is the daemon endpoint of an AgentHarborFS interpose
/// branch, `None` for every other branch.
pub fn hosted_private_paths(
    kind: &SnapshotProviderKind,
    baseline_root: &Path,
    exec_path: &Path,
    interpose_endpoint: Option<&Path>,
) -> Vec<PathBuf> {
    let paths = match (kind, interpose_endpoint) {
        (SnapshotProviderKind::AgentHarborFs, Some(endpoint)) => interpose_private_paths(endpoint),
        (SnapshotProviderKind::AgentHarborFs, None) => kernel_transport_private_paths(exec_path),
        (SnapshotProviderKind::Zfs, _) => {
            zfs_private_paths(baseline_root, exec_path, &mounted_zfs_datasets())
        }
        (SnapshotProviderKind::Btrfs, _) => btrfs_private_paths(baseline_root),
        _ => Vec::new(),
    };
    paths.into_iter().filter(|path| path != exec_path).collect()
}

/// AgentHarborFS kernel transports: for an instance at
/// `<mount>/branches/<id>/<rel>`, the mount's `branches/`, `snapshots/`,
/// `.agentharborfs/` and the branch's own `.agentharborfs/control`. A path
/// that is not below a `branches/<id>` directory gives nothing.
pub fn kernel_transport_private_paths(exec_path: &Path) -> Vec<PathBuf> {
    let components: Vec<_> = exec_path.components().collect();
    let Some(index) = components.iter().rposition(
        |component| matches!(component, std::path::Component::Normal(name) if *name == "branches"),
    ) else {
        return Vec::new();
    };
    let Some(branch) = components.get(index + 1) else {
        return Vec::new();
    };
    let mount: PathBuf = components[..index].iter().collect();
    let branches = mount.join("branches");
    vec![
        branches.clone(),
        mount.join("snapshots"),
        mount.join(".agentharborfs"),
        branches.join(branch.as_os_str()).join(".agentharborfs").join("control"),
    ]
}

/// AgentHarborFS interpose: the runtime directory holding the daemon's
/// unbound endpoint `endpoint` and its backstore, and the directory of its
/// scoped endpoints when that is elsewhere (beside a long socket path it is
/// a short per-user directory under `/tmp`).
pub fn interpose_private_paths(endpoint: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let runtime = endpoint.parent().filter(|parent| !parent.as_os_str().is_empty());
    match runtime {
        Some(runtime) => paths.push(runtime.to_path_buf()),
        None => paths.push(endpoint.to_path_buf()),
    }
    let scoped = agentharborfs_daemon::daemon::scoped_endpoint_dir_for(endpoint);
    if !runtime.is_some_and(|runtime| scoped.starts_with(runtime)) {
        paths.push(scoped);
    }
    paths
}

/// ZFS: the `.zfs/snapshot` directory of the dataset holding
/// `baseline_root`, and the mountpoint of the dataset holding `exec_path`
/// when that is another dataset (the instance's clone). `mounted` is every
/// mounted filesystem dataset with its mountpoint.
pub fn zfs_private_paths(
    baseline_root: &Path,
    exec_path: &Path,
    mounted: &[(String, PathBuf)],
) -> Vec<PathBuf> {
    let holder = |path: &Path| {
        mounted
            .iter()
            .filter(|(_, mountpoint)| mountpoint.is_absolute() && path.starts_with(mountpoint))
            .max_by_key(|(_, mountpoint)| mountpoint.components().count())
            .cloned()
    };
    let mut paths = Vec::new();
    let baseline = holder(baseline_root);
    if let Some((_, mountpoint)) = &baseline {
        paths.push(mountpoint.join(".zfs").join("snapshot"));
    }
    if let Some((dataset, mountpoint)) = holder(exec_path) {
        if baseline.as_ref().is_none_or(|(base, _)| *base != dataset) {
            paths.push(mountpoint);
        }
    }
    paths
}

/// Btrfs: the directory the provider makes snapshot and branch subvolumes
/// in, beside the source (`btrfs.rs`: `with_file_name`).
pub fn btrfs_private_paths(baseline_root: &Path) -> Vec<PathBuf> {
    baseline_root.parent().map(Path::to_path_buf).into_iter().collect()
}

/// Every mounted ZFS filesystem with its mountpoint; empty where `zfs` is
/// not available.
fn mounted_zfs_datasets() -> Vec<(String, PathBuf)> {
    use ah_process_output::ReliableOutput;
    let output = std::process::Command::new("zfs")
        .args([
            "list",
            "-H",
            "-t",
            "filesystem",
            "-o",
            "name,mountpoint,mounted",
        ])
        .stderr(std::process::Stdio::null())
        .reliable_output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next()?;
            let mountpoint = PathBuf::from(fields.next()?);
            (fields.next()? == "yes").then(|| (name.to_string(), mountpoint))
        })
        .collect()
}
