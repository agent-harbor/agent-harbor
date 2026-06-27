#![allow(dead_code)]

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::fuse_manager::AgentfsFuseManager;
use crate::interpose_manager::AgentfsInterposeManager;
use crate::server::{PeerCred, authorize_zfs_mountpoint};
use crate::types::{
    AgentfsFuseMountRequest, AgentfsInterposeMountHints, AgentfsInterposeMountRequest, Response,
};
use libc::geteuid;
use std::process::{Output, Stdio};
use std::sync::Arc;
use tokio::process::Command;
use tracing::{debug, error, warn};

fn sanitize_mount_dir_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out.truncate(128);
    out
}

async fn mount_zfs_dataset_at_temporary_mountpoint(dataset: &str) -> Result<String, String> {
    let mount_root = "/tmp/ah-zfs-clones";
    let mountpoint = format!("{}/{}", mount_root, sanitize_mount_dir_component(dataset));

    run_privileged_command("mkdir", &["-p", mount_root]).await?;
    run_privileged_command("mkdir", &["-p", &mountpoint]).await?;

    let mountpoint_arg = format!("mountpoint={}", mountpoint);
    run_privileged_command("zfs", &["set", &mountpoint_arg, dataset]).await?;

    // Clones that inherit mountpoint=legacy/none won't mount automatically. Ensure the clone
    // is mountable, then mount it at the configured mountpoint.
    let _ = run_privileged_command("zfs", &["set", "canmount=on", dataset]).await;
    if let Err(err) = run_privileged_command("zfs", &["mount", dataset]).await {
        if !err.to_ascii_lowercase().contains("already mounted") {
            return Err(err);
        }
    }

    Ok(mountpoint)
}

pub async fn handle_mount_agentfs_fuse(
    manager: &AgentfsFuseManager,
    request: AgentfsFuseMountRequest,
    session_id: &str,
) -> Response {
    debug!(operation = "handle_mount_agentfs_fuse", session_id = %session_id, mount_point = ?String::from_utf8_lossy(&request.mount_point), timeout_ms = %request.mount_timeout_ms, "Handling FUSE mount request");

    match manager.mount(request).await {
        Ok(status) => {
            debug!(operation = "handle_mount_agentfs_fuse_success", session_id = %session_id, mount_point = ?String::from_utf8_lossy(&status.mount_point), state = ?status.state, "FUSE mount request completed successfully");
            Response::agentfs_fuse_status(status)
        }
        Err(err) => {
            debug!(operation = "handle_mount_agentfs_fuse_error", session_id = %session_id, error = %err, "FUSE mount request failed");
            Response::error(err.to_string())
        }
    }
}

pub async fn handle_mount_agentfs_interpose(
    state: &Arc<crate::server::DaemonState>,
    request: AgentfsInterposeMountRequest,
    hints: Option<AgentfsInterposeMountHints>,
    session_id: &str,
) -> Response {
    let manager = state.interpose_manager();
    debug!(operation = "handle_mount_agentfs_interpose", session_id = %session_id, repo_root_len = %request.repo_root.len(), timeout_ms = %request.mount_timeout_ms, has_hints = %hints.is_some(), "Handling interpose mount request");

    match manager
        .mount(
            request,
            hints,
            state.log_level(),
            state.log_to_file(),
            state.log_dir(),
            session_id,
        )
        .await
    {
        Ok(status) => {
            debug!(operation = "handle_mount_agentfs_interpose_success", session_id = %session_id, socket_path = ?status.socket_path, runtime_dir = ?status.runtime_dir, state = ?status.state, "Interpose mount request completed successfully");
            Response::agentfs_interpose_status(status)
        }
        Err(err) => {
            debug!(operation = "handle_mount_agentfs_interpose_error", session_id = %session_id, error = %err, "Interpose mount request failed");
            Response::error(err.to_string())
        }
    }
}

pub async fn handle_unmount_agentfs_interpose(manager: &AgentfsInterposeManager) -> Response {
    match manager.unmount().await {
        Ok(()) => Response::success(),
        Err(err) => Response::error(err.to_string()),
    }
}

pub async fn handle_status_agentfs_interpose(manager: &AgentfsInterposeManager) -> Response {
    let status = manager.status().await;
    Response::agentfs_interpose_status(status)
}

pub async fn handle_unmount_agentfs_fuse(manager: &AgentfsFuseManager) -> Response {
    debug!(
        operation = "handle_unmount_agentfs_fuse",
        "Handling FUSE unmount request"
    );

    match manager.unmount().await {
        Ok(()) => {
            debug!(
                operation = "handle_unmount_agentfs_fuse_success",
                "FUSE unmount request completed successfully"
            );
            Response::success()
        }
        Err(err) => {
            debug!(operation = "handle_unmount_agentfs_fuse_error", error = %err, "FUSE unmount request failed");
            Response::error(err.to_string())
        }
    }
}

pub async fn handle_status_agentfs_fuse(manager: &AgentfsFuseManager) -> Response {
    debug!(
        operation = "handle_status_agentfs_fuse",
        "Handling FUSE status request"
    );
    let status = manager.status().await;
    debug!(operation = "handle_status_agentfs_fuse_response", mount_point = ?String::from_utf8_lossy(&status.mount_point), state = ?status.state, "FUSE status request completed");
    Response::agentfs_fuse_status(status)
}

pub async fn handle_zfs_clone(snapshot: String, clone: String) -> Response {
    debug!(operation = "zfs_clone", snapshot = %snapshot, clone = %clone, "Creating ZFS clone");

    // Validate that the snapshot exists
    if !zfs_snapshot_exists(&snapshot).await {
        debug!(operation = "zfs_clone", snapshot = %snapshot, "Snapshot does not exist; returning error");
        return Response::error(format!("ZFS snapshot {} does not exist", snapshot));
    }

    // Validate that the clone dataset doesn't already exist
    if zfs_dataset_exists(&clone).await {
        debug!(operation = "zfs_clone", clone = %clone, "Clone dataset already exists; returning error");
        return Response::error(format!("ZFS dataset {} already exists", clone));
    }

    // Execute zfs clone with elevated privileges
    match run_privileged_command("zfs", &["clone", &snapshot, &clone]).await {
        Ok(_) => {
            // Get the mountpoint of the cloned dataset. When the dataset inherits mountpoint
            // values like "legacy" or "none" it won't be mounted automatically, so we mount it
            // at a temporary location and return that path.
            let mountpoint = match get_zfs_mountpoint(&clone).await {
                Ok(mountpoint) => {
                    let mp = mountpoint.trim();
                    if mp.is_empty() || matches!(mp, "none" | "legacy") {
                        None
                    } else {
                        Some(mp.to_string())
                    }
                }
                Err(e) => {
                    warn!(operation = "zfs_clone", clone = %clone, error = %e, "Failed to get mountpoint for clone");
                    None
                }
            };

            if let Some(mountpoint) = mountpoint {
                debug!(operation = "zfs_clone", clone = %clone, mountpoint = %mountpoint, "Clone mounted (preserving original ownership)");
                Response::success_with_mountpoint(mountpoint)
            } else {
                match mount_zfs_dataset_at_temporary_mountpoint(&clone).await {
                    Ok(mountpoint) => {
                        debug!(operation = "zfs_clone", clone = %clone, mountpoint = %mountpoint, "Clone mounted at temporary mountpoint");
                        Response::success_with_mountpoint(mountpoint)
                    }
                    Err(e) => {
                        error!(operation = "zfs_clone", clone = %clone, snapshot = %snapshot, error = %e, "Failed to mount ZFS clone");
                        Response::error(format!(
                            "ZFS clone created but could not be mounted: {}",
                            e
                        ))
                    }
                }
            }
        }
        Err(e) => {
            error!(operation = "zfs_clone", clone = %clone, snapshot = %snapshot, error = %e, "Failed to create ZFS clone");
            debug!(operation = "zfs_clone", clone = %clone, error = %e, "Returning error to client for clone");
            Response::error(format!(
                "Failed to create ZFS clone {} from {}: {}",
                clone, snapshot, e
            ))
        }
    }
}

pub async fn handle_zfs_snapshot(source: String, snapshot: String) -> Response {
    debug!(operation = "zfs_snapshot", source = %source, snapshot = %snapshot, "Creating ZFS snapshot");

    // Validate that the source dataset exists
    if !zfs_dataset_exists(&source).await {
        return Response::error(format!("ZFS dataset {} does not exist", source));
    }

    // Validate that the snapshot doesn't already exist
    if zfs_snapshot_exists(&snapshot).await {
        return Response::error(format!("ZFS snapshot {} already exists", snapshot));
    }

    // Flush dirty pages on the source dataset before snapshotting.
    //
    // ZFS-on-Linux uses the kernel page cache for mmap'd writes; those
    // pages don't reach the on-disk dataset state until syncfs() or the
    // next txg commit.  Cargo's linker (lld/ld) writes test binaries via
    // mmap, so a snapshot taken immediately after `cargo build` can
    // capture the file's size + inode but see ZEROS for the data — the
    // resulting clone hands out a 48MB file of \0 bytes that exec'd
    // with ENOEXEC ("Exec format error") because the kernel sees no
    // ELF magic.
    //
    // Best-effort: syncfs() against the source mountpoint forces the
    // dirty pages to ZFS before we snapshot.  If we can't resolve the
    // mountpoint (legacy/none) we fall back to a global sync(2) — heavy
    // but correct.  Errors are logged but non-fatal; an unflushed
    // snapshot is far worse than a sync that didn't quite catch all
    // pages.
    sync_source_before_snapshot(&source).await;

    // Execute zfs snapshot with elevated privileges
    match run_privileged_command("zfs", &["snapshot", &snapshot]).await {
        Ok(_) => Response::success(),
        Err(e) => {
            error!(operation = "zfs_snapshot", snapshot = %snapshot, error = %e, "Failed to create ZFS snapshot");
            Response::error(format!("Failed to create ZFS snapshot {}: {}", snapshot, e))
        }
    }
}

/// Flush dirty pages on the ZFS dataset's mountpoint so they're captured
/// by the next `zfs snapshot`.  Tries `syncfs()` against the mountpoint
/// first (targets just that filesystem); falls back to a global `sync()`
/// if the mountpoint can't be resolved.
async fn sync_source_before_snapshot(source: &str) {
    let mountpoint = match get_zfs_mountpoint(source).await {
        Ok(mp) if !mp.is_empty() && mp != "none" && mp != "legacy" && mp != "-" => mp,
        _ => {
            // Mountpoint isn't a directory path we can open; resort to
            // a global sync.  Heavier but always correct.
            debug!(
                operation = "zfs_snapshot_sync_fallback",
                source = %source,
                "could not resolve mountpoint, doing global sync(2)"
            );
            tokio::task::spawn_blocking(|| unsafe { libc::sync() }).await.unwrap_or(());
            return;
        }
    };
    let mp_for_task = mountpoint.clone();
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let file = std::fs::File::open(&mp_for_task)?;
            // syncfs() syncs all writes on the filesystem containing the fd.
            let rc = unsafe { libc::syncfs(file.as_raw_fd()) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            // syncfs(2) is Linux-only. Other platforms fall through to the
            // global sync(2) below by reporting an error here.
            let _ = &mp_for_task;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "syncfs is Linux-only",
            ))
        }
    })
    .await;
    match result {
        Ok(Ok(())) => {
            debug!(
                operation = "zfs_snapshot_synced",
                source = %source,
                mountpoint = %mountpoint,
                "flushed dirty pages on source dataset"
            );
        }
        Ok(Err(e)) => {
            warn!(
                operation = "zfs_snapshot_sync_failed",
                source = %source,
                mountpoint = %mountpoint,
                error = %e,
                "syncfs failed; falling back to global sync(2)"
            );
            let _ = tokio::task::spawn_blocking(|| unsafe { libc::sync() }).await;
        }
        Err(join_err) => {
            warn!(
                operation = "zfs_snapshot_sync_join_failed",
                source = %source,
                error = %join_err,
                "sync task panicked"
            );
        }
    }
}

pub async fn handle_zfs_delete(target: String) -> Response {
    debug!(operation = "zfs_delete", target = %target, "Deleting ZFS dataset");

    // `zfs destroy` handles both filesystems and snapshots. Use the matching
    // existence probe so cleanup of stored snapshot IDs does not fail before it
    // reaches the destroy operation.
    let target_exists = if target.contains('@') {
        zfs_snapshot_exists(&target).await
    } else {
        zfs_dataset_exists(&target).await
    };
    if !target_exists {
        return Response::error(format!("ZFS target {} does not exist", target));
    }

    // Execute zfs destroy with elevated privileges
    match run_privileged_command("zfs", &["destroy", "-r", &target]).await {
        Ok(_) => Response::success(),
        Err(e) => {
            error!(operation = "zfs_delete", target = %target, error = %e, "Failed to delete ZFS dataset");
            Response::error(format!("Failed to delete ZFS dataset {}: {}", target, e))
        }
    }
}

/// Handle setting the mountpoint on a ZFS dataset and mounting it.
/// This is used to handle legacy mountpoint inheritance where a clone
/// inherits `mountpoint=legacy` from its parent dataset.
///
/// The operation:
/// 1. Creates the mount directory if it doesn't exist
/// 2. Sets the mountpoint property on the dataset
/// 3. Mounts the dataset if it's not already mounted
/// 4. Returns the mountpoint path on success
pub async fn handle_zfs_set_mountpoint(dataset: String, mountpoint: String) -> Response {
    let mountpoint = match authorize_zfs_mountpoint(&mountpoint) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(msg) => {
            warn!(
                operation = "zfs_set_mountpoint_denied",
                dataset = %dataset,
                mountpoint = %mountpoint,
                reason = %msg,
                "Rejected ZFS mountpoint outside allowed staging roots"
            );
            return Response::error(msg);
        }
    };

    debug!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, "Setting ZFS mountpoint");

    // Validate that the dataset exists
    if !zfs_dataset_exists(&dataset).await {
        return Response::error(format!("ZFS dataset {} does not exist", dataset));
    }

    // Create the mount directory if it doesn't exist
    if let Err(e) = std::fs::create_dir_all(&mountpoint) {
        error!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, error = %e, "Failed to create mount directory");
        return Response::error(format!(
            "Failed to create mount directory {}: {}",
            mountpoint, e
        ));
    }

    // Set the mountpoint property on the dataset
    // Note: Setting mountpoint may auto-mount the filesystem
    let set_mountpoint_arg = format!("mountpoint={}", mountpoint);
    match run_privileged_command("zfs", &["set", &set_mountpoint_arg, &dataset]).await {
        Ok(_) => {
            debug!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, "Mountpoint set successfully");
        }
        Err(e) => {
            error!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, error = %e, "Failed to set ZFS mountpoint");
            // Try to clean up the directory we created
            if let Err(cleanup_err) = std::fs::remove_dir(&mountpoint) {
                error!(
                    operation = "zfs_set_mountpoint",
                    dataset = %dataset,
                    mountpoint = %mountpoint,
                    error = %cleanup_err,
                    "Failed to remove mount directory during cleanup after mountpoint error"
                );
            }
            return Response::error(format!(
                "Failed to set ZFS mountpoint {} on {}: {}",
                mountpoint, dataset, e
            ));
        }
    }

    // Check if the dataset is already mounted after setting mountpoint
    let mounted =
        match run_privileged_command("zfs", &["get", "-H", "-o", "value", "mounted", &dataset])
            .await
        {
            Ok(output) => {
                let mounted_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                mounted_str == "yes"
            }
            Err(_) => false, // If we can't check, try to mount
        };

    // Mount the dataset only if it's not already mounted
    if !mounted {
        match run_privileged_command("zfs", &["mount", &dataset]).await {
            Ok(_) => {
                debug!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, "Dataset mounted successfully");
            }
            Err(e) => {
                error!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, error = %e, "Failed to mount ZFS dataset");
                return Response::error(format!("Failed to mount ZFS dataset {}: {}", dataset, e));
            }
        }
    }

    // Verify the mount directory exists and is accessible
    if !std::path::Path::new(&mountpoint).exists() {
        return Response::error(format!(
            "Mount directory {} does not exist after mounting",
            mountpoint
        ));
    }

    debug!(operation = "zfs_set_mountpoint", dataset = %dataset, mountpoint = %mountpoint, "ZFS mountpoint set and mounted successfully");
    Response::success_with_mountpoint(mountpoint)
}

/// Handle unmounting a ZFS dataset.
/// This is used during cleanup to unmount clones before destroying them.
pub async fn handle_zfs_unmount(dataset: String) -> Response {
    debug!(operation = "zfs_unmount", dataset = %dataset, "Unmounting ZFS dataset");

    // Check if the dataset is mounted
    let mounted = match run_privileged_command(
        "zfs",
        &["get", "-H", "-o", "value", "mounted", &dataset],
    )
    .await
    {
        Ok(output) => {
            let mounted_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
            mounted_str == "yes"
        }
        Err(e) => {
            // If we can't check, assume not mounted and return success
            debug!(operation = "zfs_unmount", dataset = %dataset, error = %e, "Could not check if dataset is mounted, assuming not mounted");
            return Response::success();
        }
    };

    if !mounted {
        debug!(operation = "zfs_unmount", dataset = %dataset, "Dataset is not mounted, nothing to do");
        return Response::success();
    }

    // Unmount the dataset
    match run_privileged_command("zfs", &["unmount", &dataset]).await {
        Ok(_) => {
            debug!(operation = "zfs_unmount", dataset = %dataset, "Dataset unmounted successfully");
            Response::success()
        }
        Err(e) => {
            error!(operation = "zfs_unmount", dataset = %dataset, error = %e, "Failed to unmount ZFS dataset");
            Response::error(format!("Failed to unmount ZFS dataset {}: {}", dataset, e))
        }
    }
}

pub async fn handle_btrfs_clone(
    source: String,
    destination: String,
    peer_cred: Option<PeerCred>,
) -> Response {
    debug!(operation = "btrfs_clone", source = %source, destination = %destination, "Creating Btrfs subvolume snapshot");

    // Validate that the source subvolume exists
    if !btrfs_subvolume_exists(&source).await {
        return Response::error(format!("Btrfs subvolume {} does not exist", source));
    }

    // Validate that the destination doesn't already exist
    if std::path::Path::new(&destination).exists() {
        return Response::error(format!("Destination {} already exists", destination));
    }

    // Execute btrfs subvolume snapshot with elevated privileges
    match run_privileged_command("btrfs", &["subvolume", "snapshot", &source, &destination]).await {
        Ok(_) => {
            // Set ownership to the requesting peer. `btrfs subvolume snapshot`
            // run by root produces a clone with the top-level directory owned
            // by root, which the sandbox's user namespace (where only the
            // peer's uid is mapped) sees as `nobody` and rejects writes to.
            // Prefer the peer's SO_PEERCRED uid; fall back to SUDO_USER for
            // legacy stdin-mode invocations that don't have a peer socket.
            if let Some(cred) = peer_cred {
                let owner = format!("{}:{}", cred.uid, cred.gid);
                if let Err(e) = run_privileged_command("chown", &["-R", &owner, &destination]).await
                {
                    warn!(
                        operation = "btrfs_clone_chown",
                        destination = %destination,
                        owner = %owner,
                        error = %e,
                        "Failed to chown btrfs clone to peer; sandbox writes will likely fail"
                    );
                }
            } else if let Some(user) = get_sudo_user() {
                let _ = run_privileged_command("chown", &["-R", &user, &destination]).await;
            }
            Response::success_with_path(destination)
        }
        Err(e) => {
            error!(operation = "btrfs_clone", source = %source, destination = %destination, error = %e, "Failed to create Btrfs snapshot");
            Response::error(format!(
                "Failed to create Btrfs snapshot {} from {}: {}",
                destination, source, e
            ))
        }
    }
}

pub async fn handle_btrfs_snapshot(
    source: String,
    destination: String,
    peer_cred: Option<PeerCred>,
) -> Response {
    // For Btrfs, clone and snapshot are the same operation (subvolume snapshot)
    handle_btrfs_clone(source, destination, peer_cred).await
}

pub async fn handle_btrfs_delete(target: String) -> Response {
    debug!(operation = "btrfs_delete", target = %target, "Deleting Btrfs subvolume");

    // Validate that the target subvolume exists
    if !btrfs_subvolume_exists(&target).await {
        return Response::error(format!("Btrfs subvolume {} does not exist", target));
    }

    // Execute btrfs subvolume delete with elevated privileges
    match run_privileged_command("btrfs", &["subvolume", "delete", "-R", &target]).await {
        Ok(_) => Response::success(),
        Err(e) => {
            error!(operation = "btrfs_delete", target = %target, error = %e, "Failed to delete Btrfs subvolume");
            Response::error(format!(
                "Failed to delete Btrfs subvolume {}: {}",
                target, e
            ))
        }
    }
}

/// Marker fragment in [`Response::Error`] returned by
/// [`handle_btrfs_qgroup_show`] when btrfs reports that qgroups aren't
/// enabled on the parent filesystem. Stable string the client matches on so
/// `AgentFsProvider::snapshot_usage` can degrade gracefully (return
/// `None` + a note) instead of surfacing the error.
pub const BTRFS_QGROUP_DISABLED_MARKER: &str = "btrfs_qgroup_disabled";

/// Handle a `Request::ZfsListSnapshot` by shelling out to
/// `zfs list -t snapshot <pool>/<ds>@<label> -H -p -o used,referenced`
/// and parsing the two tab-separated integer fields. Routed through the
/// daemon (which runs as root) because the in-sandbox user lacks
/// ZFS-delegated perms to query snapshots directly — `zfs list` from
/// inside the sandbox returns "no datasets available".
///
/// Added 2026-06-02 (Issue 3 of bench-followup-bugs) — same shape as
/// [`handle_btrfs_qgroup_show`].
pub async fn handle_zfs_list_snapshot(snapshot_id: String) -> Response {
    debug!(operation = "zfs_list_snapshot", snapshot_id = %snapshot_id, "Querying ZFS snapshot usage");

    let output = std::process::Command::new("zfs")
        .args([
            "list",
            "-t",
            "snapshot",
            "-H",
            "-p",
            "-o",
            "used,referenced",
            &snapshot_id,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut fields = stdout.split_whitespace();
            let used = fields.next().and_then(|s| s.parse::<u64>().ok());
            let referenced = fields.next().and_then(|s| s.parse::<u64>().ok());
            match (used, referenced) {
                (Some(u), Some(r)) => Response::zfs_snapshot_usage(u, r),
                _ => Response::error(format!(
                    "zfs list output had unexpected shape; first 200 bytes: {:?}",
                    stdout.chars().take(200).collect::<String>()
                )),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            error!(operation = "zfs_list_snapshot", snapshot_id = %snapshot_id, status = ?out.status, stderr = %stderr, "zfs list exited non-zero");
            Response::error(format!(
                "zfs list exited with status {}: {}",
                out.status, stderr
            ))
        }
        Err(e) => {
            error!(operation = "zfs_list_snapshot", snapshot_id = %snapshot_id, error = %e, "zfs list invocation failed");
            Response::error(format!("zfs list invocation failed: {}", e))
        }
    }
}

/// Handle a `Request::QgroupShowBtrfs` by shelling out to
/// `btrfs qgroup show -e --raw -f <path>` and parsing the result.
///
/// Returns:
/// - `Response::BtrfsQgroupUsage((excl, referenced))` on success.
/// - `Response::Error` containing [`BTRFS_QGROUP_DISABLED_MARKER`] when
///   quotas aren't enabled on the filesystem (the caller treats this as
///   "no usage available, not an error").
/// - `Response::Error` with a human-readable message for other failures
///   (parser shape mismatch, btrfs not on PATH, etc.).
pub async fn handle_btrfs_qgroup_show(path: String) -> Response {
    debug!(operation = "btrfs_qgroup_show", path = %path, "Querying Btrfs qgroup usage");

    // `-f` filters to the qgroup that corresponds to this path's subvolume,
    // returning a single row instead of every qgroup on the filesystem.
    // `--raw` emits bytes. `-e` includes the `max_excl` column (we don't
    // use it, but it matches the spec invocation and is harmless).
    let output =
        run_privileged_command("btrfs", &["qgroup", "show", "-e", "--raw", "-f", &path]).await;

    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            match parse_qgroup_show_output(&stdout) {
                Some((excl, referenced)) => Response::btrfs_qgroup_usage(excl, referenced),
                None => Response::error(format!(
                    "btrfs qgroup show output had unexpected shape; first 200 bytes: {:?}",
                    stdout.chars().take(200).collect::<String>()
                )),
            }
        }
        Err(stderr) => {
            // Btrfs prints variants like "ERROR: can't list qgroups: quota not enabled"
            // or "Quota is disabled" depending on version/path. Detect either.
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("quota not enabled")
                || lower.contains("quota is disabled")
                || lower.contains("quotas not enabled")
            {
                Response::error(format!("{}: {}", BTRFS_QGROUP_DISABLED_MARKER, stderr))
            } else {
                error!(operation = "btrfs_qgroup_show", path = %path, error = %stderr, "Failed to run btrfs qgroup show");
                Response::error(format!("btrfs qgroup show failed: {}", stderr))
            }
        }
    }
}

/// Parse the stdout of `btrfs qgroup show -e --raw -f <path>` and extract
/// `(excl, referenced)` from the first data row.
///
/// Output format (whitespace-separated columns, header + dashes prefix):
/// ```text
/// qgroupid         rfer         excl     max_excl
/// --------         ----         ----     --------
/// 0/256         4096000      1024000         none
/// ```
///
/// Header rows are skipped. Columns are: `qgroupid`, `rfer` (referenced),
/// `excl` (exclusive/used delta), `max_excl`. The spec asks for the
/// `excl` column → `used_bytes` and `referenced` column → `referenced_bytes`.
pub fn parse_qgroup_show_output(stdout: &str) -> Option<(u64, u64)> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip the header row and its dashed separator.
        if trimmed.starts_with("qgroupid") || trimmed.starts_with("--") {
            continue;
        }
        let mut fields = trimmed.split_whitespace();
        let qgroupid = fields.next()?;
        // Sanity-check: qgroupid looks like "<level>/<id>" (e.g. "0/256").
        // If the first token doesn't, the row isn't a qgroup data row.
        if !qgroupid.contains('/') {
            continue;
        }
        let rfer = fields.next()?.parse::<u64>().ok()?;
        let excl = fields.next()?.parse::<u64>().ok()?;
        return Some((excl, rfer));
    }
    None
}

fn running_as_root() -> bool {
    unsafe { geteuid() == 0 }
}

async fn run_privileged_command(program: &str, args: &[&str]) -> Result<Output, String> {
    if running_as_root() {
        run_command(program, args).await
    } else {
        let direct_error = match run_command(program, args).await {
            Ok(output) => return Ok(output),
            Err(error) => error,
        };
        let mut full_args: Vec<String> = Vec::with_capacity(args.len() + 2);
        full_args.push("-n".to_string());
        full_args.push(program.to_string());
        full_args.extend(args.iter().map(|s| s.to_string()));
        let ref_args: Vec<&str> = full_args.iter().map(|s| s.as_str()).collect();
        run_command("sudo", &ref_args)
            .await
            .map_err(|sudo_error| format!("{direct_error}; sudo fallback failed: {sudo_error}"))
    }
}

async fn run_command(program: &str, args: &[&str]) -> Result<Output, String> {
    debug!(operation = "run_command", program = %program, args = ?args, "Running command");

    let output = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("Failed to execute command '{}': {}", program, e))?;

    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(stderr.trim().to_string())
    }
}

async fn get_zfs_mountpoint(dataset: &str) -> Result<String, String> {
    let output =
        run_privileged_command("zfs", &["get", "-H", "-o", "value", "mountpoint", dataset]).await?;

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn get_sudo_user() -> Option<String> {
    std::env::var("SUDO_USER").ok().or_else(|| std::env::var("USER").ok())
}

pub async fn handle_zfs_list_snapshots(dataset: String) -> Response {
    debug!(operation = "zfs_list_snapshots", dataset = %dataset, "Listing ZFS snapshots for dataset");

    // Run zfs list to get all snapshots for this dataset
    let result = run_privileged_command(
        "zfs",
        &["list", "-t", "snapshot", "-H", "-o", "name", "-r", &dataset],
    )
    .await;

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let snapshots: Vec<String> = stdout
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_string())
                .collect();

            match serde_json::to_string(&snapshots) {
                Ok(json) => Response::success_with_list(json),
                Err(e) => Response::error(format!("Failed to serialize snapshot list: {}", e)),
            }
        }
        Err(e) => Response::error(format!("Failed to execute zfs list: {}", e)),
    }
}

pub async fn zfs_dataset_exists(dataset: &str) -> bool {
    run_privileged_command("zfs", &["list", dataset]).await.is_ok()
}

#[cfg(test)]
mod security_regression_tests {
    use super::*;

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set_os(key: &'static str, value: std::ffi::OsString) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn write_zfs_operation_test_log(test_name: &str, details: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from("target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{}-{nanos}.log", std::process::id()));
        std::fs::write(&path, details).expect("write test log");
        path
    }

    #[test]
    fn zfs_delete_handler_uses_snapshot_lookup_for_snapshot_targets() {
        use std::os::unix::fs::PermissionsExt;
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        let _guard = ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let argv_log = temp.path().join("zfs-argv.log");
        let expected_snapshot = "pool/work@ah_session_delete";
        let fake_zfs_script = format!(
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ] && [ "$2" = "-t" ] && [ "$3" = "snapshot" ] && [ "$4" = "{expected_snapshot}" ]; then
  exit 0
fi
if [ "$1" = "destroy" ] && [ "$2" = "-r" ] && [ "$3" = "{expected_snapshot}" ]; then
  exit 0
fi
printf 'unexpected zfs args:' >&2
for arg in "$@"; do
  printf ' %s' "$arg" >&2
done
printf '\n' >&2
exit 1
"#
        );
        std::fs::write(&fake_zfs, fake_zfs_script).expect("write fake zfs");
        let mut permissions =
            std::fs::metadata(&fake_zfs).expect("fake zfs metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");

        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);
        let test_log = write_zfs_operation_test_log(
            "zfs-delete-snapshot-lookup",
            "verifies DeleteZfs checks snapshot-shaped targets with \
                 `zfs list -t snapshot` before destroy\n",
        );

        let response = tokio_test::block_on(handle_zfs_delete(expected_snapshot.to_string()));

        match response {
            Response::Success(_) => {}
            Response::Error(message) => {
                panic!(
                    "snapshot delete should succeed through fake zfs; error={}; log={}",
                    String::from_utf8_lossy(&message),
                    test_log.display()
                );
            }
            other => panic!("unexpected response from snapshot delete: {other:?}"),
        }

        let argv = std::fs::read_to_string(&argv_log).expect("read fake zfs argv");
        assert!(
            argv.lines()
                .any(|line| line == format!("zfs\tlist\t-t\tsnapshot\t{expected_snapshot}")),
            "snapshot delete must probe snapshot existence, not filesystem existence; argv:\n{argv}"
        );
        assert!(
            argv.lines()
                .any(|line| line == format!("zfs\tdestroy\t-r\t{expected_snapshot}")),
            "snapshot delete must destroy the requested snapshot; argv:\n{argv}"
        );
    }

    #[tokio::test]
    async fn zfs_set_mountpoint_handler_rejects_host_path_before_dataset_lookup() {
        let log_path = write_zfs_operation_test_log(
            "zfs-set-mountpoint-handler-rejects-host-path-before-dataset-lookup",
            "verifies the privileged operation rejects unsafe mountpoints before \
             checking ZFS dataset existence or running zfs commands\n",
        );

        let response = handle_zfs_set_mountpoint(
            "pool/session/attacker-controlled-clone".to_string(),
            "/etc/sudoers.d".to_string(),
        )
        .await;

        let Response::Error(message) = response else {
            panic!(
                "unsafe mountpoint must be rejected before privileged ZFS work; log={}",
                log_path.display()
            );
        };

        let message = String::from_utf8_lossy(&message);
        assert!(
            message.contains("ZFS mountpoint") && message.contains("under one of"),
            "unexpected rejection reason: {message}; log={}",
            log_path.display()
        );
        assert!(
            !message.contains("does not exist"),
            "handler checked the dataset before enforcing mountpoint authorization: {message}; log={}",
            log_path.display()
        );
    }
}

pub async fn zfs_snapshot_exists(snapshot: &str) -> bool {
    run_privileged_command("zfs", &["list", "-t", "snapshot", snapshot])
        .await
        .is_ok()
}

pub async fn btrfs_subvolume_exists(path: &str) -> bool {
    // Check if path exists and is a btrfs subvolume
    run_privileged_command("btrfs", &["subvolume", "show", path]).await.is_ok()
}

#[cfg(test)]
mod qgroup_parse_tests {
    use super::{BTRFS_QGROUP_DISABLED_MARKER, parse_qgroup_show_output};

    #[test]
    fn parses_typical_filtered_output() {
        // `-f` filters to a single row, but the header is always present.
        let stdout = "\
qgroupid         rfer         excl     max_excl
--------         ----         ----     --------
0/256         4096000      1024000         none
";
        let (excl, rfer) = parse_qgroup_show_output(stdout).expect("parses");
        assert_eq!(excl, 1024000);
        assert_eq!(rfer, 4096000);
    }

    #[test]
    fn parses_multi_row_output_taking_first_qgroup() {
        // Without `-f`, `qgroup show` lists multiple rows; we use the first.
        let stdout = "\
qgroupid         rfer         excl     max_excl
--------         ----         ----     --------
0/5             16384        16384         none
0/256         9216000      2048000         none
0/257         9216000          8192        none
";
        let (excl, rfer) = parse_qgroup_show_output(stdout).expect("parses");
        // First data row is 0/5 (the top-level subvol qgroup).
        assert_eq!(excl, 16384);
        assert_eq!(rfer, 16384);
    }

    #[test]
    fn returns_none_for_garbage() {
        assert!(parse_qgroup_show_output("not a real qgroup table\n").is_none());
        assert!(parse_qgroup_show_output("").is_none());
        // Header only, no rows.
        let header_only = "qgroupid rfer excl max_excl\n-------- ---- ---- --------\n";
        assert!(parse_qgroup_show_output(header_only).is_none());
    }

    #[test]
    fn quota_disabled_marker_is_stable() {
        // Smoke-test that the marker constant is non-empty and stable so
        // the client-side detection won't silently break if it changes.
        assert!(!BTRFS_QGROUP_DISABLED_MARKER.is_empty());
        assert_eq!(BTRFS_QGROUP_DISABLED_MARKER, "btrfs_qgroup_disabled");
    }
}
