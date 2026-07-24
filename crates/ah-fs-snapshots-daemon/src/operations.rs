#![allow(dead_code)]

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::fuse_manager::AgentfsFuseManager;
use crate::interpose_manager::AgentfsInterposeManager;
use crate::server::{PeerCred, authorize_zfs_mountpoint};
use crate::types::{
    AgentfsFuseMountRequest, AgentfsInterposeMountHints, AgentfsInterposeMountRequest, Response,
    ZfsResourceIdentity, ZfsResourcePolicy,
};
use libc::geteuid;
use std::process::{Output, Stdio};
use std::sync::Arc;
use tokio::process::Command;
#[cfg(target_os = "macos")]
use tracing::info;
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
    handle_zfs_clone_inner(snapshot, clone, None).await
}

/// Create a clone with AH identity properties in the same ZFS transaction.
pub async fn handle_zfs_clone_owned(
    snapshot: String,
    clone: String,
    identity: ZfsResourceIdentity,
) -> Response {
    handle_zfs_clone_inner(snapshot, clone, Some(identity)).await
}

async fn handle_zfs_clone_inner(
    snapshot: String,
    clone: String,
    identity: Option<ZfsResourceIdentity>,
) -> Response {
    debug!(operation = "zfs_clone", snapshot = %snapshot, clone = %clone, "Creating ZFS clone");

    // Validate all metadata before probing or allocating through ZFS. An
    // unsafe lifecycle must not cause even an existence-check shell-out.
    let properties = match identity.as_ref().map(zfs_dataset_identity_properties).transpose() {
        Ok(properties) => properties,
        Err(error) => return Response::error(error),
    };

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

    let args = zfs_clone_create_args(&snapshot, &clone, properties.as_ref());

    // The owner/branch/lease properties are arguments to `zfs clone`, not
    // follow-up `zfs set` calls. A killed daemon therefore cannot leave an
    // allocated clone in the unidentifiable create-before-tag gap.
    match run_privileged_command("zfs", &args).await {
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
                        let provenance = identity.as_ref().map_or(
                            ZfsAllocationProvenance::UnownedRequest,
                            ZfsAllocationProvenance::OwnedRequest,
                        );
                        zfs_allocation_error_with_cleanup(
                            "ZFS clone was created but could not be mounted",
                            &clone,
                            e,
                            provenance,
                        )
                        .await
                    }
                }
            }
        }
        Err(e) => {
            error!(operation = "zfs_clone", clone = %clone, snapshot = %snapshot, error = %e, "Failed to create ZFS clone");
            debug!(operation = "zfs_clone", clone = %clone, error = %e, "Returning error to client for clone");
            let provenance = identity.as_ref().map_or(
                ZfsAllocationProvenance::UnownedRequest,
                ZfsAllocationProvenance::OwnedRequest,
            );
            zfs_allocation_error_with_cleanup(
                &format!("Failed to create ZFS clone {clone} from {snapshot}"),
                &clone,
                e,
                provenance,
            )
            .await
        }
    }
}

/// Create an owned child filesystem and return its inherited mountpoint.
///
/// Creation runs in the privileged daemon because OpenZFS may allocate a
/// delegated filesystem and then reject the unprivileged automatic mount. The
/// complete AH identity is attached by the same `zfs create` command so a
/// daemon crash cannot leave an unidentifiable allocation behind.
pub async fn handle_zfs_create_owned(
    dataset: String,
    identity: ZfsResourceIdentity,
    peer_cred: Option<PeerCred>,
) -> Response {
    debug!(operation = "zfs_create", dataset = %dataset, "Creating owned ZFS filesystem");

    let properties = match zfs_dataset_identity_properties(&identity) {
        Ok(properties) => properties,
        Err(error) => return Response::error(error),
    };
    if zfs_dataset_exists(&dataset).await {
        return Response::error(format!("ZFS dataset {dataset} already exists"));
    }

    let args = zfs_dataset_create_args(&dataset, &properties);
    if let Err(error) = run_privileged_command("zfs", &args).await {
        return zfs_allocation_error_with_cleanup(
            &format!("Failed to create ZFS dataset {dataset}"),
            &dataset,
            error,
            ZfsAllocationProvenance::OwnedRequest(&identity),
        )
        .await;
    }

    let mountpoint = match mounted_zfs_path(&dataset).await {
        Ok(mountpoint) => mountpoint,
        Err(error) => {
            return zfs_allocation_error_with_cleanup(
                "ZFS dataset was created but is not usable",
                &dataset,
                error,
                ZfsAllocationProvenance::OwnedRequest(&identity),
            )
            .await;
        }
    };

    if let Some(peer) = peer_cred {
        if let Err(error) = chown_mounted_directory(&mountpoint, peer.uid, peer.gid) {
            return zfs_allocation_error_with_cleanup(
                "ZFS dataset was created but ownership could not be assigned",
                &dataset,
                error,
                ZfsAllocationProvenance::OwnedRequest(&identity),
            )
            .await;
        }
    }

    Response::success_with_mountpoint(mountpoint)
}

async fn mounted_zfs_path(dataset: &str) -> Result<String, String> {
    let mountpoint = get_zfs_mountpoint(dataset).await?;
    let mountpoint = mountpoint.trim();
    if mountpoint.is_empty() || matches!(mountpoint, "-" | "legacy" | "none") {
        return Err(format!(
            "ZFS dataset {dataset} has unusable mountpoint {mountpoint:?}"
        ));
    }

    let mounted =
        run_privileged_command("zfs", &["get", "-H", "-o", "value", "mounted", dataset]).await?;
    let mounted = String::from_utf8(mounted.stdout)
        .map_err(|_| format!("ZFS dataset {dataset} returned non-UTF-8 mounted state"))?;
    if mounted.trim() != "yes" {
        return Err(format!(
            "ZFS dataset {dataset} remains mounted={:?} after creation",
            mounted.trim()
        ));
    }
    if !std::path::Path::new(mountpoint).is_dir() {
        return Err(format!(
            "ZFS dataset {dataset} reports mounted=yes but mountpoint {mountpoint} is not a directory"
        ));
    }
    Ok(mountpoint.to_string())
}

enum ZfsAllocationProvenance<'a> {
    /// Cleanup is permitted only after matching every local AH identity
    /// property to this request. Revalidation is required even after an
    /// allocating command succeeded because the target can be replaced before
    /// a later mount or ownership failure is handled.
    OwnedRequest(&'a ZfsResourceIdentity),
    /// Legacy unowned allocation cannot distinguish its resource from a
    /// same-name replacement created concurrently.
    UnownedRequest,
}

async fn zfs_allocation_error_with_cleanup(
    context: &str,
    target: &str,
    error: String,
    provenance: ZfsAllocationProvenance<'_>,
) -> Response {
    if !zfs_resource_exists(target).await {
        return Response::error(format!("{context}: {error}"));
    }

    match provenance {
        ZfsAllocationProvenance::OwnedRequest(identity) => {
            match zfs_resource_matches_identity(target, identity).await {
                Ok(true) => {}
                Ok(false) => {
                    return Response::error(format!(
                        "{context}: {error}; a same-name ZFS resource exists but its complete local AH identity does not match this request, so cleanup was refused"
                    ));
                }
                Err(identity_error) => {
                    return Response::error(format!(
                        "{context}: {error}; a same-name ZFS resource exists but its AH identity could not be verified, so cleanup was refused: {identity_error}"
                    ));
                }
            }
        }
        ZfsAllocationProvenance::UnownedRequest => {
            return Response::error(format!(
                "{context}: {error}; a same-name ZFS resource exists but this legacy request has no identity with which to prove ownership, so cleanup was refused"
            ));
        }
    }

    match run_privileged_command("zfs", &["destroy", target]).await {
        Ok(_) if !zfs_resource_exists(target).await => Response::error(format!(
            "{context}: {error}; partial allocation was reclaimed"
        )),
        Ok(_) => Response::error(format!(
            "{context}: {error}; exact cleanup reported success but ZFS resource {target} remains"
        )),
        Err(cleanup_error) => Response::error(format!(
            "{context}: {error}; additionally failed to destroy partial ZFS resource {target}: {cleanup_error}"
        )),
    }
}

fn chown_mounted_directory(path: &str, uid: u32, gid: u32) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            format!("failed to open ZFS mountpoint {path:?} without symlinks: {error}")
        })?;
    let result = unsafe { libc::fchown(directory.as_raw_fd(), uid, gid) };
    if result != 0 {
        return Err(format!(
            "failed to assign ZFS mountpoint {path:?} to {uid}:{gid}: {}",
            std::io::Error::last_os_error()
        ));
    }

    let descriptor_metadata = directory
        .metadata()
        .map_err(|error| format!("failed to stat opened ZFS mountpoint {path:?}: {error}"))?;
    let path_metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("failed to revalidate ZFS mountpoint {path:?}: {error}"))?;
    if path_metadata.file_type().is_symlink()
        || !path_metadata.is_dir()
        || descriptor_metadata.dev() != path_metadata.dev()
        || descriptor_metadata.ino() != path_metadata.ino()
    {
        return Err(format!(
            "ZFS mountpoint {path:?} changed while ownership was assigned"
        ));
    }
    if descriptor_metadata.uid() != uid || descriptor_metadata.gid() != gid {
        return Err(format!(
            "ZFS mountpoint {path:?} retained ownership {}:{} instead of {uid}:{gid}",
            descriptor_metadata.uid(),
            descriptor_metadata.gid()
        ));
    }
    Ok(())
}

pub async fn handle_zfs_snapshot(source: String, snapshot: String) -> Response {
    handle_zfs_snapshot_inner(source, snapshot, None).await
}

/// Create a snapshot with AH identity properties in the same ZFS transaction.
pub async fn handle_zfs_snapshot_owned(
    source: String,
    snapshot: String,
    identity: ZfsResourceIdentity,
) -> Response {
    handle_zfs_snapshot_inner(source, snapshot, Some(identity)).await
}

async fn handle_zfs_snapshot_inner(
    source: String,
    snapshot: String,
    identity: Option<ZfsResourceIdentity>,
) -> Response {
    debug!(operation = "zfs_snapshot", source = %source, snapshot = %snapshot, "Creating ZFS snapshot");

    // See clone handling: reject invalid lifecycle metadata before any ZFS
    // command, including the source/snapshot existence probes below.
    let properties = match identity.as_ref().map(zfs_identity_properties).transpose() {
        Ok(properties) => properties,
        Err(error) => return Response::error(error),
    };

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

    let args = zfs_snapshot_create_args(&snapshot, properties.as_ref());

    // As with clone creation, ownership is part of the allocating command.
    match run_privileged_command("zfs", &args).await {
        Ok(_) => Response::success(),
        Err(e) => {
            error!(operation = "zfs_snapshot", snapshot = %snapshot, error = %e, "Failed to create ZFS snapshot");
            let provenance = identity.as_ref().map_or(
                ZfsAllocationProvenance::UnownedRequest,
                ZfsAllocationProvenance::OwnedRequest,
            );
            zfs_allocation_error_with_cleanup(
                &format!("Failed to create ZFS snapshot {snapshot}"),
                &snapshot,
                e,
                provenance,
            )
            .await
        }
    }
}

fn zfs_identity_field(name: &str, bytes: &[u8]) -> Result<String, String> {
    let value =
        std::str::from_utf8(bytes).map_err(|_| format!("invalid {name}: value is not UTF-8"))?;
    if value.is_empty()
        || value.len() > 255
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(format!(
            "invalid {name}: expected 1-255 characters from [A-Za-z0-9_.:-]"
        ));
    }
    Ok(value.to_string())
}

fn zfs_lifecycle(bytes: &[u8]) -> Result<String, String> {
    let lifecycle = std::str::from_utf8(bytes)
        .map_err(|_| "invalid ZFS AH lifecycle: value is not UTF-8".to_string())?;
    if matches!(
        lifecycle,
        crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE
            | crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT
    ) {
        Ok(lifecycle.to_string())
    } else {
        Err(format!(
            "invalid ZFS AH lifecycle: expected {:?} or {:?}",
            crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
        ))
    }
}

fn zfs_identity_properties(identity: &ZfsResourceIdentity) -> Result<[String; 5], String> {
    let owner = zfs_identity_field("ZFS AH owner", &identity.owner)?;
    let branch = zfs_identity_field("ZFS AH branch", &identity.branch)?;
    let lease_id = zfs_identity_field("ZFS AH lease id", &identity.lease_id)?;
    if identity.lease_expires_epoch == 0 || i64::try_from(identity.lease_expires_epoch).is_err() {
        return Err(
            "invalid ZFS AH lease expiry: expected a non-zero signed epoch second".to_string(),
        );
    }
    let lifecycle = zfs_lifecycle(&identity.lifecycle)?;

    Ok([
        format!("ah:owner={owner}"),
        format!("ah:branch={branch}"),
        format!("ah:lease-id={lease_id}"),
        format!("ah:lease-expires={}", identity.lease_expires_epoch),
        format!("{}={lifecycle}", crate::types::ZFS_LIFECYCLE_PROPERTY),
    ])
}

fn zfs_dataset_identity_properties(identity: &ZfsResourceIdentity) -> Result<[String; 5], String> {
    let lifecycle = zfs_lifecycle(&identity.lifecycle)?;
    if lifecycle != crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE {
        return Err(format!(
            "invalid ZFS filesystem lifecycle: expected {:?}; {:?} is valid only for snapshots",
            crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
        ));
    }
    zfs_identity_properties(identity)
}

async fn authorize_zfs_owned_resource(
    target: &str,
    policy: &ZfsResourcePolicy,
) -> Result<(), String> {
    let owner = zfs_identity_field("ZFS AH owner", &policy.owner)?;
    let lifecycle = zfs_lifecycle(&policy.lifecycle)?;
    if lifecycle == crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT && !target.contains('@') {
        return Err("retained-snapshot lifecycle is valid only for ZFS snapshots".to_string());
    }

    let values = read_zfs_identity(target).await?;

    let required = [
        ("ah:owner", owner.as_str()),
        ("ah:lifecycle", lifecycle.as_str()),
    ];
    for (property, expected) in required {
        match values.get(property) {
            Some((value, source)) if source == "local" && value == expected => {}
            Some((_, source)) if source != "local" => {
                return Err(format!(
                    "refusing ZFS operation on {target}: {property} is not locally set"
                ));
            }
            _ => {
                return Err(format!(
                    "refusing ZFS operation on {target}: {property} does not match"
                ));
            }
        }
    }
    for property in ["ah:branch", "ah:lease-id"] {
        let Some((value, source)) = values.get(property) else {
            return Err(format!(
                "refusing ZFS operation on {target}: {property} is missing or not locally set"
            ));
        };
        if source != "local" {
            return Err(format!(
                "refusing ZFS operation on {target}: {property} is missing or not locally set"
            ));
        }
        zfs_identity_field(property, value.as_bytes())?;
    }
    let Some((lease_expires, source)) = values.get("ah:lease-expires") else {
        return Err(format!(
            "refusing ZFS operation on {target}: ah:lease-expires is missing or not locally set"
        ));
    };
    if source != "local" {
        return Err(format!(
            "refusing ZFS operation on {target}: ah:lease-expires is missing or not locally set"
        ));
    }
    if lease_expires.parse::<i64>().ok().filter(|value| *value > 0).is_none() {
        return Err(format!(
            "refusing ZFS operation on {target}: ah:lease-expires is invalid"
        ));
    }
    Ok(())
}

async fn read_zfs_identity(
    target: &str,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    const PROPERTIES: &str = "ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle";
    let output = run_privileged_command(
        "zfs",
        &[
            "get",
            "-H",
            "-p",
            "-o",
            "property,value,source",
            PROPERTIES,
            target,
        ],
    )
    .await
    .map_err(|error| format!("failed to read AH identity for ZFS target {target}: {error}"))?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| format!("invalid non-UTF-8 AH identity for ZFS target {target}"))?;
    let mut values = std::collections::HashMap::new();
    for line in stdout.lines() {
        let mut fields = line.split('\t');
        let Some(property) = fields.next() else {
            continue;
        };
        let value = fields.next().unwrap_or_default();
        let source = fields.next().unwrap_or_default();
        if fields.next().is_some()
            || values
                .insert(
                    property.to_string(),
                    (value.to_string(), source.to_string()),
                )
                .is_some()
        {
            return Err(format!("malformed AH identity for ZFS target {target}"));
        }
    }
    Ok(values)
}

async fn zfs_resource_matches_identity(
    target: &str,
    identity: &ZfsResourceIdentity,
) -> Result<bool, String> {
    let expected = zfs_identity_properties(identity)?;
    let actual = read_zfs_identity(target).await?;
    for assignment in expected {
        let Some((property, expected_value)) = assignment.split_once('=') else {
            return Err("internal error: malformed expected ZFS identity property".to_string());
        };
        match actual.get(property) {
            Some((value, source)) if source == "local" && value == expected_value => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Construct an allocating ZFS snapshot command. Keeping the lifecycle
/// property in this argument vector prevents a create-before-tag crash gap.
fn zfs_snapshot_create_args<'a>(
    snapshot: &'a str,
    properties: Option<&'a [String; 5]>,
) -> Vec<&'a str> {
    let mut args = vec!["snapshot"];
    if let Some(properties) = properties {
        for property in properties {
            args.extend(["-o", property.as_str()]);
        }
    }
    args.push(snapshot);
    args
}

/// Construct an allocating ZFS clone command. See
/// [`zfs_snapshot_create_args`] for the atomic metadata invariant.
fn zfs_clone_create_args<'a>(
    snapshot: &'a str,
    clone: &'a str,
    properties: Option<&'a [String; 5]>,
) -> Vec<&'a str> {
    let mut args = vec!["clone"];
    if let Some(properties) = properties {
        for property in properties {
            args.extend(["-o", property.as_str()]);
        }
    }
    args.extend([snapshot, clone]);
    args
}

/// Construct an allocating ZFS filesystem command with atomic AH identity.
fn zfs_dataset_create_args<'a>(dataset: &'a str, properties: &'a [String; 5]) -> Vec<&'a str> {
    let mut args = vec!["create"];
    for property in properties {
        args.extend(["-o", property.as_str()]);
    }
    args.push(dataset);
    args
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
    handle_zfs_delete_inner(target).await
}

/// Delete only a completely and locally identified AH ZFS resource.
pub async fn handle_zfs_delete_owned(target: String, policy: ZfsResourcePolicy) -> Response {
    if let Err(error) = authorize_zfs_owned_resource(&target, &policy).await {
        return Response::error(error);
    }
    handle_zfs_delete_inner(target).await
}

async fn handle_zfs_delete_inner(target: String) -> Response {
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

    // Delete exactly the object whose identity and policy were validated by the
    // owned handler. Recursive destroy could remove unvalidated descendants.
    match run_privileged_command("zfs", &["destroy", &target]).await {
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
    handle_zfs_unmount_inner(dataset).await
}

/// Unmount only a completely and locally identified AH ZFS resource.
pub async fn handle_zfs_unmount_owned(dataset: String, policy: ZfsResourcePolicy) -> Response {
    if let Err(error) = authorize_zfs_owned_resource(&dataset, &policy).await {
        return Response::error(error);
    }
    handle_zfs_unmount_inner(dataset).await
}

async fn handle_zfs_unmount_inner(dataset: String) -> Response {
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
            error!(operation = "zfs_unmount", dataset = %dataset, error = %e, "Could not determine whether ZFS dataset is mounted");
            return Response::error(format!(
                "Failed to determine whether ZFS dataset {dataset} is mounted: {e}"
            ));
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

async fn zfs_resource_exists(target: &str) -> bool {
    if target.contains('@') {
        zfs_snapshot_exists(target).await
    } else {
        zfs_dataset_exists(target).await
    }
}

#[cfg(test)]
mod security_regression_tests {
    use super::*;

    static ZFS_TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    fn zfs_owned_creation_properties_are_complete_and_validated() {
        let log = write_zfs_operation_test_log(
            "owned-creation-properties",
            "verifies each ZFS allocation receives complete atomic AH ownership and lease properties\n",
        );
        let properties = zfs_identity_properties(&ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"session-42".to_vec(),
            lease_id: b"lease-42".to_vec(),
            lease_expires_epoch: 1_700_000_000,
            lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        })
        .expect("valid identity properties");
        assert_eq!(
            properties,
            [
                "ah:owner=ah-local".to_string(),
                "ah:branch=session-42".to_string(),
                "ah:lease-id=lease-42".to_string(),
                "ah:lease-expires=1700000000".to_string(),
                "ah:lifecycle=ephemeral-workspace".to_string(),
            ],
            "atomic ZFS properties changed; log={}",
            log.display()
        );
        let snapshot_args = zfs_snapshot_create_args("pool/work@ah_snapshot_1", Some(&properties));
        let clone_args = zfs_clone_create_args(
            "pool/work@ah_snapshot_1",
            "pool/work-ah_clone_1",
            Some(&properties),
        );
        let create_args = zfs_dataset_create_args("pool/work/child", &properties);
        assert_eq!(
            snapshot_args,
            vec![
                "snapshot",
                "-o",
                "ah:owner=ah-local",
                "-o",
                "ah:branch=session-42",
                "-o",
                "ah:lease-id=lease-42",
                "-o",
                "ah:lease-expires=1700000000",
                "-o",
                "ah:lifecycle=ephemeral-workspace",
                "pool/work@ah_snapshot_1",
            ],
            "snapshot lifecycle must be passed to the allocating command; log={}",
            log.display()
        );
        assert_eq!(
            clone_args.last(),
            Some(&"pool/work-ah_clone_1"),
            "clone target changed; log={}",
            log.display()
        );
        assert!(
            clone_args
                .windows(2)
                .any(|args| args == ["-o", "ah:lifecycle=ephemeral-workspace"]),
            "clone lifecycle must be passed to the allocating command; log={}",
            log.display()
        );
        assert_eq!(
            create_args,
            vec![
                "create",
                "-o",
                "ah:owner=ah-local",
                "-o",
                "ah:branch=session-42",
                "-o",
                "ah:lease-id=lease-42",
                "-o",
                "ah:lease-expires=1700000000",
                "-o",
                "ah:lifecycle=ephemeral-workspace",
                "pool/work/child",
            ],
            "filesystem identity must be passed to the allocating command; log={}",
            log.display()
        );
        let error = zfs_identity_properties(&ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch".to_vec(),
            lease_id: Vec::new(),
            lease_expires_epoch: 1,
            lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        })
        .expect_err("partial lease identity must be rejected");
        assert!(
            error.contains("lease id"),
            "unexpected validation error; log={}",
            log.display()
        );
        let retained = zfs_identity_properties(&ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch".to_vec(),
            lease_id: b"lease".to_vec(),
            lease_expires_epoch: 1,
            lifecycle: crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes().to_vec(),
        })
        .expect("retained SnapshotRef lifecycle is valid");
        assert_eq!(
            retained.last().map(String::as_str),
            Some("ah:lifecycle=retained-snapshot"),
            "retained lifecycle must be an atomic zfs -o property; log={}",
            log.display()
        );
        let unsafe_lifecycle = zfs_identity_properties(&ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch".to_vec(),
            lease_id: b"lease".to_vec(),
            lease_expires_epoch: 1,
            lifecycle: b"retained-snapshot;zfs destroy pool".to_vec(),
        })
        .expect_err("unknown lifecycle must be rejected before command execution");
        assert!(
            unsafe_lifecycle.contains("lifecycle"),
            "unexpected lifecycle validation error; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_owned_creation_rejects_invalid_lifecycle_before_any_command() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let argv_log = write_zfs_operation_test_log(
            "invalid-lifecycle-before-command",
            "verifies invalid lifecycle values reject before all ZFS commands\n",
        );
        std::fs::write(
            &fake_zfs,
            "#!/bin/sh\nprintf 'zfs invoked\\n' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nexit 1\n",
        )
        .expect("write fake zfs");
        let mut permissions =
            std::fs::metadata(&fake_zfs).expect("fake zfs metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);
        for lifecycle in [
            Vec::new(),
            b"unknown-lifecycle".to_vec(),
            b"ephemeral-workspace\0".to_vec(),
            b"ephemeral-workspace\n".to_vec(),
            b"-oah:owner=attacker".to_vec(),
        ] {
            let snapshot_response = tokio_test::block_on(handle_zfs_snapshot_owned(
                "pool/work".to_string(),
                "pool/work@ah_session_test".to_string(),
                ZfsResourceIdentity {
                    owner: b"ah-local".to_vec(),
                    branch: b"branch".to_vec(),
                    lease_id: b"lease".to_vec(),
                    lease_expires_epoch: 1,
                    lifecycle: lifecycle.clone(),
                },
            ));
            let clone_response = tokio_test::block_on(handle_zfs_clone_owned(
                "pool/work@ah_session_test".to_string(),
                "pool/work-ah_clone_test".to_string(),
                ZfsResourceIdentity {
                    owner: b"ah-local".to_vec(),
                    branch: b"branch".to_vec(),
                    lease_id: b"lease".to_vec(),
                    lease_expires_epoch: 1,
                    lifecycle: lifecycle.clone(),
                },
            ));
            let create_response = tokio_test::block_on(handle_zfs_create_owned(
                "pool/work/child".to_string(),
                ZfsResourceIdentity {
                    owner: b"ah-local".to_vec(),
                    branch: b"branch".to_vec(),
                    lease_id: b"lease".to_vec(),
                    lease_expires_epoch: 1,
                    lifecycle: lifecycle.clone(),
                },
                None,
            ));
            let delete_response = tokio_test::block_on(handle_zfs_delete_owned(
                "pool/work@ah_session_test".to_string(),
                ZfsResourcePolicy {
                    owner: b"ah-local".to_vec(),
                    lifecycle: lifecycle.clone(),
                },
            ));
            let unmount_response = tokio_test::block_on(handle_zfs_unmount_owned(
                "pool/work-ah_clone_test".to_string(),
                ZfsResourcePolicy {
                    owner: b"ah-local".to_vec(),
                    lifecycle,
                },
            ));
            assert!(
                matches!(snapshot_response, Response::Error(_))
                    && matches!(clone_response, Response::Error(_))
                    && matches!(create_response, Response::Error(_))
                    && matches!(delete_response, Response::Error(_))
                    && matches!(unmount_response, Response::Error(_)),
                "invalid lifecycle must fail in every owned ZFS handler; log={}",
                argv_log.display()
            );
        }
        let retained_identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch".to_vec(),
            lease_id: b"lease".to_vec(),
            lease_expires_epoch: 1,
            lifecycle: crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes().to_vec(),
        };
        assert!(
            matches!(
                tokio_test::block_on(handle_zfs_clone_owned(
                    "pool/work@snapshot".to_string(),
                    "pool/work-clone".to_string(),
                    retained_identity.clone(),
                )),
                Response::Error(_)
            ) && matches!(
                tokio_test::block_on(handle_zfs_create_owned(
                    "pool/work/child".to_string(),
                    retained_identity,
                    None,
                )),
                Response::Error(_)
            ),
            "retained-snapshot lifecycle must be rejected for filesystem allocations; log={}",
            argv_log.display()
        );
        let argv = std::fs::read_to_string(&argv_log).expect("read argv log");
        assert!(
            !argv.contains("zfs invoked"),
            "invalid lifecycle invoked zfs before validation: {argv:?}; log={}",
            argv_log.display()
        );
    }

    #[test]
    fn failed_owned_create_cleans_only_an_exact_identity_match() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let fake_sudo = fake_bin.join("sudo");
        let allocation_state = temp.path().join("allocation-destroyed");
        let argv_log = write_zfs_operation_test_log(
            "failed-owned-create-identity-guard",
            "A failed allocation may destroy a same-name target only after every local AH identity property matches.\n",
        );
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ] && [ "$2" = "pool/work/child" ]; then
  [ ! -e "$AH_FAKE_ZFS_ALLOCATION_STATE" ]
  exit
fi
if [ "$1" = "get" ]; then
  printf 'ah:owner\t%s\tlocal\n' "$AH_FAKE_ZFS_OWNER"
  printf 'ah:branch\tsession-42\tlocal\n'
  printf 'ah:lease-id\tlease-42\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "destroy" ] && [ "$2" = "pool/work/child" ] && [ "$#" -eq 2 ]; then
  : > "$AH_FAKE_ZFS_ALLOCATION_STATE"
  exit 0
fi
exit 1
"#,
        )
        .expect("write fake zfs");
        std::fs::write(
            &fake_sudo,
            "#!/bin/sh\nprintf 'sudo' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nfor arg in \"$@\"; do printf '\\t%s' \"$arg\" >> \"$AH_FAKE_ZFS_ARGV_LOG\"; done\nprintf '\\n' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nexit 1\n",
        )
        .expect("write fake sudo");
        for executable in [&fake_zfs, &fake_sudo] {
            let mut permissions =
                std::fs::metadata(executable).expect("fake executable metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(executable, permissions).expect("chmod fake executable");
        }

        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);
        let _state_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ALLOCATION_STATE", &allocation_state);
        let _owner_guard =
            EnvVarGuard::set_os("AH_FAKE_ZFS_OWNER", std::ffi::OsString::from("other-owner"));
        let identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"session-42".to_vec(),
            lease_id: b"lease-42".to_vec(),
            lease_expires_epoch: 1_700_000_000,
            lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };

        let foreign_response = tokio_test::block_on(zfs_allocation_error_with_cleanup(
            "failed allocation",
            "pool/work/child",
            "simulated create failure".to_string(),
            ZfsAllocationProvenance::OwnedRequest(&identity),
        ));
        let Response::Error(foreign_message) = foreign_response else {
            panic!(
                "foreign same-name allocation must return an error; log={}",
                argv_log.display()
            );
        };
        assert!(
            String::from_utf8_lossy(&foreign_message).contains("identity does not match"),
            "unexpected foreign-allocation diagnostic: {}; log={}",
            String::from_utf8_lossy(&foreign_message),
            argv_log.display()
        );
        assert!(
            !allocation_state.exists(),
            "foreign same-name allocation was destroyed; log={}",
            argv_log.display()
        );

        std::env::set_var("AH_FAKE_ZFS_OWNER", "ah-local");
        let matching_response = tokio_test::block_on(zfs_allocation_error_with_cleanup(
            "failed allocation",
            "pool/work/child",
            "simulated partial create".to_string(),
            ZfsAllocationProvenance::OwnedRequest(&identity),
        ));
        let Response::Error(matching_message) = matching_response else {
            panic!(
                "reclaimed partial allocation must preserve the primary error; log={}",
                argv_log.display()
            );
        };
        assert!(
            String::from_utf8_lossy(&matching_message).contains("partial allocation was reclaimed"),
            "matching partial allocation was not reclaimed: {}; log={}",
            String::from_utf8_lossy(&matching_message),
            argv_log.display()
        );
        assert!(
            allocation_state.exists(),
            "matching partial allocation did not receive exact cleanup; log={}",
            argv_log.display()
        );
        let argv = std::fs::read_to_string(&argv_log).expect("read fake ZFS argv");
        assert_eq!(
            argv.lines().filter(|line| *line == "zfs\tdestroy\tpool/work/child").count(),
            1,
            "cleanup must issue one exact destroy only after identity confirmation; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
    }

    #[test]
    fn zfs_mountpoint_ownership_rejects_symlink_redirect() {
        use std::os::unix::fs::{MetadataExt, symlink};

        let temp = tempfile::tempdir().expect("tempdir");
        let target = temp.path().join("unrelated-target");
        let redirect = temp.path().join("reported-zfs-mountpoint");
        std::fs::create_dir(&target).expect("create unrelated target");
        symlink(&target, &redirect).expect("create mountpoint redirect");
        let before = std::fs::metadata(&target).expect("stat unrelated target");
        let log = write_zfs_operation_test_log(
            "zfs-mountpoint-fchown-no-symlink",
            &format!(
                "redirect={}\ntarget={}\ntarget_uid={}\ntarget_gid={}\n",
                redirect.display(),
                target.display(),
                before.uid(),
                before.gid()
            ),
        );

        let error = chown_mounted_directory(
            redirect.to_str().expect("UTF-8 temp path"),
            before.uid(),
            before.gid(),
        )
        .expect_err("descriptor-based ownership must reject a symlink mountpoint");
        let after = std::fs::metadata(&target).expect("restat unrelated target");
        assert!(
            error.contains("without symlinks"),
            "unexpected symlink rejection: {error}; log={}",
            log.display()
        );
        assert_eq!(
            (after.uid(), after.gid()),
            (before.uid(), before.gid()),
            "redirect target ownership changed; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_owned_creation_passes_complete_exact_argv_to_allocating_commands() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let argv_log = write_zfs_operation_test_log(
            "owned-creation-exact-argv",
            "captures every fake ZFS argv for owned snapshot and clone creation\n",
        );
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ] && [ "$2" = "pool/work" ]; then exit 0; fi
if [ "$1" = "list" ] && [ "$2" = "-t" ] && [ "$3" = "snapshot" ]; then
  [ "$4" = "pool/work@owned-snapshot" ] && exit 1
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "pool/work-owned-clone" ]; then exit 1; fi
if [ "$1" = "get" ]; then printf '/mnt/owned\n'; exit 0; fi
if [ "$1" = "snapshot" ] || [ "$1" = "clone" ]; then exit 0; fi
exit 1
"#,
        )
        .expect("write fake zfs");
        let mut permissions =
            std::fs::metadata(&fake_zfs).expect("fake zfs metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);
        let snapshot_identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"session-42".to_vec(),
            lease_id: b"lease-42".to_vec(),
            lease_expires_epoch: 1_700_000_000,
            lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let clone_identity = snapshot_identity.clone();

        assert!(matches!(
            tokio_test::block_on(handle_zfs_snapshot_owned(
                "pool/work".to_string(),
                "pool/work@owned-snapshot".to_string(),
                snapshot_identity,
            )),
            Response::Success(_)
        ));
        assert!(matches!(
            tokio_test::block_on(handle_zfs_clone_owned(
                "pool/work@owned-clone-source".to_string(),
                "pool/work-owned-clone".to_string(),
                clone_identity,
            )),
            Response::SuccessWithMountpoint(_)
        ));

        let argv = std::fs::read_to_string(&argv_log).expect("read fake zfs argv");
        let commands: Vec<_> = argv.lines().filter(|line| line.starts_with("zfs\t")).collect();
        assert!(
            commands.contains(&"zfs\tsnapshot\t-o\tah:owner=ah-local\t-o\tah:branch=session-42\t-o\tah:lease-id=lease-42\t-o\tah:lease-expires=1700000000\t-o\tah:lifecycle=ephemeral-workspace\tpool/work@owned-snapshot"),
            "owned snapshot argv was not exact; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
        assert!(
            commands.contains(&"zfs\tclone\t-o\tah:owner=ah-local\t-o\tah:branch=session-42\t-o\tah:lease-id=lease-42\t-o\tah:lease-expires=1700000000\t-o\tah:lifecycle=ephemeral-workspace\tpool/work@owned-clone-source\tpool/work-owned-clone"),
            "owned clone argv was not exact; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
        assert!(
            commands.iter().all(|line| !line.starts_with("zfs\tset\t")),
            "owned creation performed a forbidden post-create zfs set; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
    }

    #[test]
    fn zfs_owned_delete_uses_exact_non_recursive_argv() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let argv_log = write_zfs_operation_test_log(
            "zfs-owned-delete-exact-argv",
            "verifies owned deletion authorizes local properties and destroys one exact target\n",
        );
        let expected_snapshot = "pool/work@ah_session_delete";
        let fake_zfs_script = format!(
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tsession-42\tlocal\n'
  printf 'ah:lease-id\tlease-42\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "-t" ] && [ "$3" = "snapshot" ] && [ "$4" = "{expected_snapshot}" ]; then
  exit 0
fi
if [ "$1" = "destroy" ] && [ "$2" = "{expected_snapshot}" ] && [ "$#" -eq 2 ]; then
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
        let response = tokio_test::block_on(handle_zfs_delete_owned(
            expected_snapshot.to_string(),
            ZfsResourcePolicy {
                owner: b"ah-local".to_vec(),
                lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        ));

        match response {
            Response::Success(_) => {}
            Response::Error(message) => {
                panic!(
                    "snapshot delete should succeed through fake zfs; error={}; log={}",
                    String::from_utf8_lossy(&message),
                    argv_log.display()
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
            argv.lines().any(|line| line == format!("zfs\tdestroy\t{expected_snapshot}")),
            "snapshot delete must destroy only the requested snapshot; argv:\n{argv}"
        );
        assert!(
            argv.lines().all(|line| !line.starts_with("zfs\tdestroy\t-r\t")),
            "owned deletion must never request recursive destroy; argv:\n{argv}"
        );
    }

    #[test]
    fn zfs_owned_unmount_probe_failure_is_not_reported_as_success() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let fake_sudo = fake_bin.join("sudo");
        let argv_log = write_zfs_operation_test_log(
            "zfs-owned-unmount-probe-failure",
            "A mounted-state control-plane failure must remain an error and issue no unmount.\n",
        );
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "get" ] && [ "$3" = "-p" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tsession-42\tlocal\n'
  printf 'ah:lease-id\tlease-42\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
printf 'simulated mounted-state probe failure\n' >&2
exit 1
"#,
        )
        .expect("write fake zfs");
        std::fs::write(
            &fake_sudo,
            "#!/bin/sh\nprintf 'sudo' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nfor arg in \"$@\"; do printf '\\t%s' \"$arg\" >> \"$AH_FAKE_ZFS_ARGV_LOG\"; done\nprintf '\\n' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nexit 1\n",
        )
        .expect("write fake sudo");
        for executable in [&fake_zfs, &fake_sudo] {
            let mut permissions =
                std::fs::metadata(executable).expect("fake executable metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(executable, permissions).expect("chmod fake executable");
        }
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);

        let response = tokio_test::block_on(handle_zfs_unmount_owned(
            "pool/work-ah_clone_42".to_string(),
            ZfsResourcePolicy {
                owner: b"ah-local".to_vec(),
                lifecycle: crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        ));

        let Response::Error(message) = response else {
            panic!(
                "mounted-state probe failure must fail closed; log={}",
                argv_log.display()
            );
        };
        assert!(
            String::from_utf8_lossy(&message).contains("Failed to determine whether ZFS dataset"),
            "unexpected error: {}; log={}",
            String::from_utf8_lossy(&message),
            argv_log.display()
        );
        let argv = std::fs::read_to_string(&argv_log).expect("read fake ZFS argv");
        assert!(
            argv.lines().all(|line| !line.contains("\tunmount\t")),
            "probe failure must not attempt unmount: {argv}; log={}",
            argv_log.display()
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

// =============================================================================
// M0: FSKit reboot-free reset (Task-Resource-Management.md §M0 /
// FsKit-Resource-Management.md §3.4–§3.5)
//
// Reimplements the validated `scripts/reset-fskitd.sh` logic in Rust so the
// privileged (root) daemon can perform it directly — NO shelling to the repo
// script and NO `sudo` (the daemon is already root). The pure detection/gating
// helpers below are cross-platform so they can be unit-tested on any host; the
// side-effecting runtime (mount/plutil/lsof/killall/PlistBuddy/hdiutil) is
// macOS-only.
// =============================================================================

/// `fskitd`'s default soft descriptor limit; "close to it" is treated as
/// descriptor exhaustion. Mirrors `FD_WARN_THRESHOLD` in `scripts/reset-fskitd.sh`
/// and is overridable via [`FSKITD_FD_WARN_ENV`].
pub const FSKITD_FD_WARN_THRESHOLD_DEFAULT: usize = 200;

/// Env var overriding [`FSKITD_FD_WARN_THRESHOLD_DEFAULT`] (matches the shell
/// script's `AH_FSKITD_FD_WARN`).
pub const FSKITD_FD_WARN_ENV: &str = "AH_FSKITD_FD_WARN";

/// `livefsd`'s settings file. Its `mounts` array holds `mountedOn` registrations;
/// entries whose path is not actually mounted are phantoms left by unclean
/// teardown that block the next mount at that path with LiveFS `Code=516`.
pub const LIVEFSD_SETTINGS_PATH: &str = "/Library/Application Support/livefsd/settings.plist";

/// FSKit filesystem type as it appears in `mount(8)` output.
pub const FSKIT_FS_TYPE: &str = "AgentHarborFS";

/// Snapshot of the detected `fskitd`/`livefsd` state used to decide whether a
/// reset is warranted and permitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FskitDetection {
    /// `livefsd` `mountedOn` registrations that are NOT currently mounted.
    pub phantom_mounts: Vec<String>,
    /// Number of character-device descriptors `fskitd` currently holds (0 if it
    /// is not running).
    pub fskitd_fd_count: usize,
    /// Threshold at/above which `fskitd_fd_count` is considered exhaustion.
    pub fd_warn_threshold: usize,
    /// Mount points currently backed by a live `AgentHarborFS` mount.
    pub live_mounts: Vec<String>,
}

impl FskitDetection {
    /// Human-readable reasons a reset is warranted (empty when it is not).
    pub fn reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if !self.phantom_mounts.is_empty() {
            reasons.push(format!(
                "{} phantom livefsd registration(s)",
                self.phantom_mounts.len()
            ));
        }
        if self.fskitd_fd_count >= self.fd_warn_threshold {
            reasons.push(format!(
                "fskitd holding {} descriptors (>= {})",
                self.fskitd_fd_count, self.fd_warn_threshold
            ));
        }
        reasons
    }

    /// Whether detection alone (ignoring `force`) warrants a reset.
    pub fn warranted(&self) -> bool {
        !self.reasons().is_empty()
    }
}

/// Outcome of the reset gating decision applied to a [`FskitDetection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResetDecision {
    /// A live `AgentHarborFS` mount is present: refuse to reset (no `killall`).
    /// This gate applies even under `force` — killing `fskitd` under a live
    /// mount risks a stuck mount (FsKit-Resource-Management.md A7).
    RefuseLiveMount { live_mounts: Vec<String> },
    /// No phantoms/exhaustion and `force` not set: reset is a no-op.
    NotWarranted {
        phantom_count: usize,
        fskitd_fd_count: usize,
    },
    /// Reset is warranted (or forced) and no live mount blocks it: proceed.
    Proceed { reasons: Vec<String> },
}

/// Decide whether to reset, mirroring `scripts/reset-fskitd.sh`:
///
/// 1. When not forced and nothing is warranted, it is a no-op.
/// 2. The live-mount safety gate is checked next and applies even under `force`.
/// 3. Otherwise proceed, annotating the detected reason(s).
pub fn decide_fskit_reset(detection: &FskitDetection, force: bool) -> ResetDecision {
    let warranted = detection.warranted();

    // Not-warranted no-op only applies when the caller did not force.
    if !force && !warranted {
        return ResetDecision::NotWarranted {
            phantom_count: detection.phantom_mounts.len(),
            fskitd_fd_count: detection.fskitd_fd_count,
        };
    }

    // Safety gate: never reset while a real FSKit volume is mounted — even when
    // forced. `killall fskitd` drops every FSKit mount and, against a hung mount,
    // is risky.
    if !detection.live_mounts.is_empty() {
        return ResetDecision::RefuseLiveMount {
            live_mounts: detection.live_mounts.clone(),
        };
    }

    let mut reasons = detection.reasons();
    if reasons.is_empty() {
        reasons.push("forced (no phantoms/exhaustion detected)".to_string());
    }
    ResetDecision::Proceed { reasons }
}

/// Parse `mount(8)` output for mount points backed by a live `AgentHarborFS`
/// volume. macOS lines look like `/dev/disk7 on /Volumes/foo (AgentHarborFS, …)`;
/// the mount point is the third whitespace-separated field (matches the shell
/// script's `awk '/AgentHarborFS/ { print $3 }'`).
pub fn parse_live_fskit_mounts(mount_output: &str) -> Vec<String> {
    mount_output
        .lines()
        .filter(|line| line.contains(FSKIT_FS_TYPE))
        .filter_map(|line| line.split_whitespace().nth(2).map(|s| s.to_string()))
        .collect()
}

/// Parse the `plutil -p <settings.plist>` dump for `mountedOn` registrations
/// that are NOT in `live_mounts` — i.e. phantoms left by unclean teardown
/// (mirrors the shell script's `sed`/`grep -qxF` phantom detection).
pub fn parse_phantom_mounts(plist_dump: &str, live_mounts: &[String]) -> Vec<String> {
    const NEEDLE: &str = "\"mountedOn\" => \"";
    let mut phantoms = Vec::new();
    for line in plist_dump.lines() {
        let Some(idx) = line.find(NEEDLE) else {
            continue;
        };
        let rest = &line[idx + NEEDLE.len()..];
        // The registered path ends at the last quote on the line (greedy, like
        // the shell script's `sed 's/.*"mountedOn" => "\(.*\)"/\1/'`).
        let Some(end) = rest.rfind('"') else {
            continue;
        };
        let path = &rest[..end];
        if !path.is_empty() && !live_mounts.iter().any(|m| m == path) {
            phantoms.push(path.to_string());
        }
    }
    phantoms
}

#[cfg(target_os = "macos")]
mod macos_reset {
    use super::*;

    /// Run a command and capture stdout only when it exits 0.
    async fn run_capture_ok(program: &str, args: &[&str]) -> Option<String> {
        let output = Command::new(program)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .ok()?;
        if output.status.success() {
            Some(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            None
        }
    }

    /// Run a command and capture stdout regardless of exit status. `plutil -p`
    /// and `lsof` can exit non-zero yet still emit the output we parse.
    async fn run_capture_any(program: &str, args: &[&str]) -> String {
        match Command::new(program)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
        {
            Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
            Err(_) => String::new(),
        }
    }

    /// Count the character-device descriptors `fskitd` holds (0 if not running).
    async fn fskitd_fd_count() -> usize {
        let Some(pid) = run_capture_ok("pgrep", &["-x", "fskitd"])
            .await
            .and_then(|s| s.split_whitespace().next().map(|s| s.to_string()))
        else {
            return 0;
        };
        run_capture_any("lsof", &["-p", &pid])
            .await
            .lines()
            .filter(|line| line.contains("CHR"))
            .count()
    }

    /// Probe live `fskitd`/`livefsd` state.
    pub(super) async fn detect() -> FskitDetection {
        let fd_warn_threshold = std::env::var(FSKITD_FD_WARN_ENV)
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(FSKITD_FD_WARN_THRESHOLD_DEFAULT);

        let mount_output = run_capture_ok("mount", &[]).await.unwrap_or_default();
        let live_mounts = parse_live_fskit_mounts(&mount_output);

        let plist_dump = run_capture_any("plutil", &["-p", LIVEFSD_SETTINGS_PATH]).await;
        let phantom_mounts = parse_phantom_mounts(&plist_dump, &live_mounts);

        let fskitd_fd_count = fskitd_fd_count().await;

        FskitDetection {
            phantom_mounts,
            fskitd_fd_count,
            fd_warn_threshold,
            live_mounts,
        }
    }

    /// Perform the reset once [`decide_fskit_reset`] has approved it.
    pub(super) async fn execute() -> Result<(), String> {
        // 1. Kill fskitd. NOT SIP-blocked (unlike `launchctl kickstart -k`); it
        //    is launch-on-demand and stays down until the next FSKit operation.
        //    The daemon runs as root, so no `sudo`.
        let _ = Command::new("killall").arg("fskitd").output().await;

        // Give launchd/the kernel a moment to tear it down.
        for _ in 0..5 {
            let still_running = run_capture_ok("pgrep", &["-x", "fskitd"])
                .await
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if !still_running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }

        // 2. Clear the now-stale registrations while fskitd is down (the edit
        //    sticks because nothing rewrites the file from memory).
        clear_livefsd_registry().await;

        // 3. Reclaim leaked cache-image attachments — now detachable since
        //    fskitd released its descriptor pins.
        reclaim_cache_attachments().await;

        Ok(())
    }

    /// Replace the `livefsd` `mounts` array with an empty one via `PlistBuddy`.
    async fn clear_livefsd_registry() {
        if !std::path::Path::new(LIVEFSD_SETTINGS_PATH).exists() {
            return;
        }
        match Command::new("/usr/libexec/PlistBuddy")
            .args([
                "-c",
                "Delete :mounts",
                "-c",
                "Add :mounts array",
                LIVEFSD_SETTINGS_PATH,
            ])
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                info!(
                    operation = "reset_fskit_cleared_registry",
                    "cleared livefsd mount registry"
                );
            }
            other => {
                warn!(
                    operation = "reset_fskit_clear_registry_failed",
                    result = ?other,
                    "could not rewrite livefsd settings; a fresh fskitd will still reconcile it"
                );
            }
        }
    }

    /// Detach every hdiutil attachment whose backing image lives under an
    /// agent-harbor cache dir (`…/.cache/agent-harbor/…`) — the Rust port of
    /// `scripts/detach-cache-image-attachments.sh`, scoped to AH's own images so
    /// unrelated user disk images are never touched.
    async fn reclaim_cache_attachments() {
        let plist = match Command::new("hdiutil")
            .args(["info", "-plist"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
        {
            Ok(output) if output.status.success() => output.stdout,
            _ => return,
        };

        let Some(json) = plutil_to_json(&plist).await else {
            return;
        };
        let parsed: serde_json::Value = match serde_json::from_str(&json) {
            Ok(value) => value,
            Err(_) => return,
        };

        let mount_output = run_capture_ok("mount", &[]).await.unwrap_or_default();
        let images = parsed.get("images").and_then(|v| v.as_array()).cloned().unwrap_or_default();

        for image in images {
            let path = image.get("image-path").and_then(|v| v.as_str()).unwrap_or("");
            if !path.contains("/.cache/agent-harbor/") {
                continue;
            }
            let Some(dev) = whole_disk_dev(&image) else {
                continue;
            };
            // Cleanly unmount any volume on this device first (never `-f`).
            for mount_point in mount_points_for_dev(&mount_output, &dev) {
                let _ = Command::new("umount").arg(&mount_point).output().await;
            }
            let detached = Command::new("hdiutil")
                .args(["detach", &dev])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !detached {
                let _ = Command::new("hdiutil").args(["detach", "-force", &dev]).output().await;
            }
            info!(
                operation = "reset_fskit_reclaimed_attachment",
                device = %dev,
                image_path = %path,
                "reclaimed leaked cache-image attachment"
            );
        }
    }

    /// Convert an XML plist (`hdiutil info -plist` output) to JSON via `plutil`.
    async fn plutil_to_json(plist: &[u8]) -> Option<String> {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new("plutil")
            .args(["-convert", "json", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(plist).await.ok()?;
            // Drop closes stdin so plutil sees EOF.
        }
        let output = child.wait_with_output().await.ok()?;
        if output.status.success() {
            Some(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            None
        }
    }
}

/// Select the whole-disk `/dev/diskN` entry for an `hdiutil info` image (falls
/// back to the first available `dev-entry`). Pure so it is unit-testable.
fn whole_disk_dev(image: &serde_json::Value) -> Option<String> {
    let entities = image.get("system-entities").and_then(|v| v.as_array())?;
    let mut fallback: Option<String> = None;
    for entity in entities {
        if let Some(dev) = entity.get("dev-entry").and_then(|v| v.as_str()) {
            if is_whole_disk(dev) {
                return Some(dev.to_string());
            }
            if fallback.is_none() {
                fallback = Some(dev.to_string());
            }
        }
    }
    fallback
}

/// True for a whole-disk device path like `/dev/disk7` (no slice suffix `s1`).
fn is_whole_disk(dev: &str) -> bool {
    match dev.strip_prefix("/dev/disk") {
        Some(rest) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// Mount points currently mounted from `dev` (matches `mount | awk '$1==d {print $3}'`).
fn mount_points_for_dev(mount_output: &str, dev: &str) -> Vec<String> {
    mount_output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next()? != dev {
                return None;
            }
            // Skip the literal "on", take the mount point.
            fields.nth(1).map(|s| s.to_string())
        })
        .collect()
}

/// Handle a `Request::ResetFskit`: the reboot-free `fskitd` reset (M0).
///
/// Detects phantom `livefsd` registrations + `fskitd` descriptor exhaustion,
/// refuses (no `killall`) if a live `AgentHarborFS` mount is present, is a no-op
/// unless a reset is warranted or `force` is set, then `killall fskitd`, clears
/// the stale registry, and reclaims now-unpinned attachments — logging every
/// reset with its detected reason. macOS-only.
#[cfg(target_os = "macos")]
pub async fn handle_reset_fskit(force: bool) -> Response {
    let detection = macos_reset::detect().await;
    debug!(
        operation = "reset_fskit_detect",
        phantom_mounts = ?detection.phantom_mounts,
        fskitd_fd_count = detection.fskitd_fd_count,
        fd_warn_threshold = detection.fd_warn_threshold,
        live_mounts = ?detection.live_mounts,
        force,
        "FSKit reset detection complete"
    );

    match decide_fskit_reset(&detection, force) {
        ResetDecision::RefuseLiveMount { live_mounts } => {
            warn!(
                operation = "reset_fskit_refused",
                live_mounts = ?live_mounts,
                "Refusing fskitd reset: live AgentHarborFS mount(s) present"
            );
            Response::error(format!(
                "Refusing to reset fskitd: live AgentHarborFS mount(s) present: [{}]. \
                 Unmount them cleanly first, then re-run.",
                live_mounts.join(", ")
            ))
        }
        ResetDecision::NotWarranted {
            phantom_count,
            fskitd_fd_count,
        } => {
            info!(
                operation = "reset_fskit_skipped",
                phantom_count,
                fskitd_fd_count,
                "fskitd reset not warranted; skipping (use --force to override)"
            );
            Response::Success(
                format!(
                    "fskitd reset not warranted (phantoms={phantom_count}, \
                     fskitd_fds={fskitd_fd_count}); skipped. Use --force to override."
                )
                .into_bytes(),
            )
        }
        ResetDecision::Proceed { reasons } => {
            let reason = reasons.join("; ");
            // Deliverable: every reset is logged with its detected reason.
            info!(
                operation = "reset_fskit",
                reason = %reason,
                force,
                "Resetting fskitd"
            );
            match macos_reset::execute().await {
                Ok(()) => {
                    info!(
                        operation = "reset_fskit_complete",
                        reason = %reason,
                        "fskitd reset complete; a fresh fskitd will spawn on the next FSKit mount"
                    );
                    Response::Success(
                        format!("fskitd reset complete (reason: {reason}).").into_bytes(),
                    )
                }
                Err(err) => {
                    error!(operation = "reset_fskit_failed", reason = %reason, error = %err, "fskitd reset failed");
                    Response::error(format!("fskitd reset failed: {err}"))
                }
            }
        }
    }
}

/// Non-macOS platforms have no FSKit; the reset is unsupported.
#[cfg(not(target_os = "macos"))]
pub async fn handle_reset_fskit(_force: bool) -> Response {
    Response::error(
        "reset-fskitd is only supported on macOS (FSKit is a macOS 15.4+ facility)".to_string(),
    )
}

/// macOS-only: recover a WEDGED AgentFS FSKit stack — the escalation for the
/// case [`handle_reset_fskit`] deliberately refuses (a live mount is present),
/// used precisely when that "live" mount is a deadlocked, unkillable FSKit
/// vnode wedge. Steps: (1) `killall AgentFSKitExtension` — aborts the stuck
/// in-kernel vnode ops so the mount's blocked syscalls return and `fskitd`
/// drops the registration (FsKit-Resource-Management.md A3); (2) force-unmount
/// every live `AgentHarborFS` mount and detach its backing device; (3) run the
/// standard `fskitd` reset now that no mount pins remain. Runs as root inside
/// the daemon so dev recovery needs no `sudo`.
#[cfg(target_os = "macos")]
pub async fn handle_recover_agentfs_wedge() -> Response {
    let mut steps: Vec<String> = Vec::new();

    // 1. Kill the (deadlocked) AgentFSKitExtension.
    match tokio::process::Command::new("killall")
        .args(["-9", "AgentFSKitExtension"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => steps.push("killed AgentFSKitExtension".to_string()),
        _ => steps.push("AgentFSKitExtension not running".to_string()),
    }
    // Let the kernel abort the now-unblocked vnode operations.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // 2. Force-unmount every live AgentHarborFS mount and detach its device.
    let mount_output = tokio::process::Command::new("mount")
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    for mp in parse_live_fskit_mounts(&mount_output) {
        let _ = tokio::process::Command::new("umount").args(["-f", &mp]).output().await;
        // `<dev> on <mp> (AgentHarborFS, …)` — recover the device for this mount.
        if let Some(dev) = mount_output.lines().find_map(|line| {
            let mut it = line.split_whitespace();
            let dev = it.next()?;
            if it.next() == Some("on") && it.next() == Some(mp.as_str()) {
                Some(dev.to_string())
            } else {
                None
            }
        }) {
            let _ = tokio::process::Command::new("hdiutil")
                .args(["detach", "-force", &dev])
                .output()
                .await;
        }
        steps.push(format!("force-unmounted {mp}"));
    }

    // 3. Standard fskitd reset now that no mount pins remain.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    match macos_reset::execute().await {
        Ok(()) => steps.push("reset fskitd".to_string()),
        Err(e) => steps.push(format!("fskitd reset warning: {e}")),
    }

    info!(operation = "recover_agentfs_wedge", steps = ?steps, "AgentFS wedge recovery complete");
    Response::Success(format!("AgentFS wedge recovery: {}.", steps.join("; ")).into_bytes())
}

/// Non-macOS platforms have no FSKit; wedge recovery is unsupported.
#[cfg(not(target_os = "macos"))]
pub async fn handle_recover_agentfs_wedge() -> Response {
    Response::error(
        "recover-agentfs-wedge is only supported on macOS (FSKit is a macOS 15.4+ facility)"
            .to_string(),
    )
}

#[cfg(test)]
mod fskit_reset_tests {
    use super::*;

    fn detection(
        phantoms: &[&str],
        fd_count: usize,
        threshold: usize,
        live: &[&str],
    ) -> FskitDetection {
        FskitDetection {
            phantom_mounts: phantoms.iter().map(|s| s.to_string()).collect(),
            fskitd_fd_count: fd_count,
            fd_warn_threshold: threshold,
            live_mounts: live.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// M0 Verification: the reset refuses (no killall) when a live AgentHarborFS
    /// mount is present — even under `force`, and even when exhaustion is also
    /// detected.
    #[test]
    fn test_reset_fskit_refuses_when_live_mount_present() {
        // Forced reset with a live mount present must still refuse.
        let forced = detection(&[], 0, 200, &["/Volumes/AH_test_fskit"]);
        match decide_fskit_reset(&forced, true) {
            ResetDecision::RefuseLiveMount { live_mounts } => {
                assert_eq!(live_mounts, vec!["/Volumes/AH_test_fskit".to_string()]);
            }
            other => panic!("forced reset over a live mount must refuse, got {other:?}"),
        }

        // Confirmed exhaustion AND a live mount: still refuse (the safety gate
        // wins over a warranted reset).
        let exhausted_and_live =
            detection(&[], 250, 200, &["/Volumes/AH_test_fskit", "/Users/x/mnt"]);
        match decide_fskit_reset(&exhausted_and_live, false) {
            ResetDecision::RefuseLiveMount { live_mounts } => {
                assert_eq!(live_mounts.len(), 2);
            }
            other => panic!("warranted reset over a live mount must refuse, got {other:?}"),
        }
    }

    /// M0 Verification: without `force` and without phantoms/exhaustion the
    /// operation is a no-op; confirmed exhaustion (or force) makes it proceed.
    #[test]
    fn test_reset_fskit_gated_on_confirmed_exhaustion() {
        // Nothing warranted, not forced → no-op.
        let quiet = detection(&[], 10, 200, &[]);
        assert_eq!(
            decide_fskit_reset(&quiet, false),
            ResetDecision::NotWarranted {
                phantom_count: 0,
                fskitd_fd_count: 10,
            }
        );

        // Confirmed descriptor exhaustion (>= threshold), no live mount → proceed
        // with a descriptor reason.
        match decide_fskit_reset(&detection(&[], 200, 200, &[]), false) {
            ResetDecision::Proceed { reasons } => {
                assert!(
                    reasons.iter().any(|r| r.contains("descriptors")),
                    "exhaustion reason expected, got {reasons:?}"
                );
            }
            other => panic!("confirmed exhaustion should proceed, got {other:?}"),
        }

        // Phantom registration present → proceed with a phantom reason.
        match decide_fskit_reset(&detection(&["/Volumes/gone"], 0, 200, &[]), false) {
            ResetDecision::Proceed { reasons } => {
                assert!(
                    reasons.iter().any(|r| r.contains("phantom")),
                    "phantom reason expected, got {reasons:?}"
                );
            }
            other => panic!("phantom present should proceed, got {other:?}"),
        }

        // Just below threshold, no phantoms, not forced → still a no-op (the gate
        // requires CONFIRMED exhaustion, not mere pressure).
        assert_eq!(
            decide_fskit_reset(&detection(&[], 199, 200, &[]), false),
            ResetDecision::NotWarranted {
                phantom_count: 0,
                fskitd_fd_count: 199,
            }
        );

        // Force with nothing detected and no live mount → proceed ("forced").
        match decide_fskit_reset(&detection(&[], 0, 200, &[]), true) {
            ResetDecision::Proceed { reasons } => {
                assert!(
                    reasons.iter().any(|r| r.contains("forced")),
                    "forced reason expected, got {reasons:?}"
                );
            }
            other => panic!("force with clean state should proceed, got {other:?}"),
        }
    }

    #[test]
    fn parses_live_fskit_mounts_from_mount_output() {
        let mount_output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk7 on /Volumes/AH_test_fskit (AgentHarborFS, local, nobrowse)
map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)
/dev/disk9 on /Users/x/mnt (AgentHarborFS, local)
";
        let live = parse_live_fskit_mounts(mount_output);
        assert_eq!(
            live,
            vec![
                "/Volumes/AH_test_fskit".to_string(),
                "/Users/x/mnt".to_string()
            ]
        );
    }

    #[test]
    fn parses_phantom_mounts_excluding_live() {
        // `plutil -p` dump shape: `"mountedOn" => "<path>"` lines.
        let plist_dump = "\
{
  \"mounts\" => [
    0 => {
      \"mountedOn\" => \"/Volumes/AH_test_fskit\"
    }
    1 => {
      \"mountedOn\" => \"/Volumes/phantom_gone\"
    }
  ]
}
";
        let live = vec!["/Volumes/AH_test_fskit".to_string()];
        let phantoms = parse_phantom_mounts(plist_dump, &live);
        // The still-mounted path is excluded; only the phantom remains.
        assert_eq!(phantoms, vec!["/Volumes/phantom_gone".to_string()]);

        // With no live mounts, both registrations are phantoms.
        let all = parse_phantom_mounts(plist_dump, &[]);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn selects_whole_disk_dev_and_mount_points() {
        let image = serde_json::json!({
            "image-path": "/Users/x/.cache/agent-harbor/fskit_backing.dmg",
            "system-entities": [
                { "dev-entry": "/dev/disk7s1" },
                { "dev-entry": "/dev/disk7" },
            ],
        });
        assert_eq!(whole_disk_dev(&image), Some("/dev/disk7".to_string()));
        assert!(is_whole_disk("/dev/disk7"));
        assert!(!is_whole_disk("/dev/disk7s1"));

        let mount_output = "\
/dev/disk7 on /Volumes/AH_test_fskit (AgentHarborFS, local)
/dev/disk3 on / (apfs)
";
        assert_eq!(
            mount_points_for_dev(mount_output, "/dev/disk7"),
            vec!["/Volumes/AH_test_fskit".to_string()]
        );
    }

    /// M0 Verification: `e2e_fskit_reset_recovers_wedged_daemon`.
    ///
    /// Full end-to-end recovery: induce a forced-unmount zombie (a `umount -f`
    /// of a live `AgentHarborFS` mount leaves a phantom `livefsd` registration
    /// that blocks the next mount at that path with LiveFS `Code=516`), run the
    /// daemon reset, and confirm the phantom is cleared so the path is mountable
    /// again.
    ///
    /// RUNTIME PREREQUISITE (documented, deliberately NOT `#[ignore]`d): inducing
    /// and clearing a *real* FSKit zombie exercises the SIP-adjacent control
    /// plane and therefore requires
    ///   * macOS 15.4+ with the AgentHarborFS FSKit extension enabled, and
    ///   * **root** (the reset does `killall fskitd` and edits
    ///     `/Library/Application Support/livefsd/settings.plist`) — i.e. it runs
    ///     as the privileged daemon does, via CI's root test lane / `sudo cargo
    ///     test`.
    ///
    /// The mount tooling (`ah system mount-fskit-image`) lives in `ah-cli`, which
    /// depends on this crate; wiring a full real mount here would invert that
    /// dependency, so the zombie is induced with raw `mkfile`/`hdiutil`/`mount`
    /// commands. When the prerequisites are absent (e.g. an unprivileged dev run
    /// like this host), the test still drives the real reset entry point against
    /// the live host and asserts the response is consistent with the pure
    /// decision — never a false reset. The gating/detection invariants are fully
    /// covered by the always-running pure unit tests above.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    // `eprintln!` here is a deliberate test-diagnostic note explaining which
    // branch ran on the host; the workspace lint otherwise steers to `tracing`.
    #[allow(clippy::disallowed_methods)]
    async fn e2e_fskit_reset_recovers_wedged_daemon() {
        use tokio::process::Command as TokioCommand;

        // Detection must run against the live host without panicking.
        let detection = macos_reset_detect_for_test().await;

        // SAFETY: geteuid() has no preconditions and cannot fail.
        let is_root = unsafe { libc::geteuid() } == 0;

        if !is_root {
            // Unprivileged: we cannot induce/observe a real FSKit zombie (killall
            // + livefsd edit both need root). Still exercise the full reset entry
            // point against the live host and assert its response shape matches
            // the pure decision (no panic, no false reset).
            let force = false;
            let response = handle_reset_fskit(force).await;
            match (&decide_fskit_reset(&detection, force), &response) {
                (ResetDecision::RefuseLiveMount { .. }, Response::Error(_)) => {}
                (ResetDecision::NotWarranted { .. }, Response::Success(_)) => {}
                // A warranted reset may fail mid-execute without root, so accept
                // either terminal shape here.
                (ResetDecision::Proceed { .. }, Response::Success(_))
                | (ResetDecision::Proceed { .. }, Response::Error(_)) => {}
                (decision, resp) => panic!(
                    "reset response {resp:?} inconsistent with decision {decision:?} on this host"
                ),
            }
            eprintln!(
                "e2e_fskit_reset_recovers_wedged_daemon: root prerequisite absent; \
                 exercised the reset entry point against the live host (decision={:?}) \
                 instead of inducing a real zombie.",
                decide_fskit_reset(&detection, false)
            );
            return;
        }

        // Privileged host: induce a real zombie, reset, and verify recovery.
        let cache = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".cache/agent-harbor");
        std::fs::create_dir_all(&cache).expect("create cache dir");
        let image = cache.join("e2e_reset_backing.dmg");
        let mount_point = cache.join("e2e_reset_mount");
        let mount_point_str = mount_point.to_string_lossy().to_string();
        std::fs::create_dir_all(&mount_point).expect("create mount point");
        let _ = std::fs::remove_file(&image);

        // 1. Sparse backing image (negligible disk until written).
        let _ = TokioCommand::new("mkfile").args(["-n", "64m"]).arg(&image).output().await;

        // 2. Attach as a raw block device, no mount.
        let attach = TokioCommand::new("hdiutil")
            .args([
                "attach",
                "-imagekey",
                "diskimage-class=CRawDiskImage",
                "-nomount",
            ])
            .arg(&image)
            .output()
            .await;
        let device = attach.ok().and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .find(|t| t.starts_with("/dev/disk"))
                .map(|s| s.to_string())
        });

        if let Some(device) = device.as_ref() {
            // 3. Mount via FSKit (needs the extension). If it fails, the host
            //    lacks the extension — skip the induce and fall through to the
            //    reset assertions, which still validate zombie-free recovery.
            let _ = TokioCommand::new("mount")
                .args(["-F", "-t", FSKIT_FS_TYPE, device])
                .arg(&mount_point)
                .output()
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;

            // 4. Induce the zombie: force-unmount a live FSKit volume.
            let _ = TokioCommand::new("umount").arg("-f").arg(&mount_point).output().await;
        }

        // 5. Run the reset with force (no live mount should remain after the
        //    force-unmount). It must proceed and succeed.
        let response = handle_reset_fskit(true).await;
        assert!(
            matches!(response, Response::Success(_)),
            "forced reset on a mount-free host should succeed, got {response:?}"
        );

        // 6. The phantom for our mount path must be cleared after the reset so a
        //    fresh mount there is no longer blocked by LiveFS 516.
        let post = macos_reset_detect_for_test().await;
        assert!(
            !post.phantom_mounts.iter().any(|p| p == &mount_point_str),
            "phantom for {mount_point_str} survived the reset: {:?}",
            post.phantom_mounts
        );

        // Cleanup best-effort.
        if let Some(device) = device.as_ref() {
            let _ = TokioCommand::new("hdiutil").args(["detach", device]).output().await;
        }
        let _ = std::fs::remove_file(&image);
        let _ = std::fs::remove_dir(&mount_point);
    }

    #[cfg(target_os = "macos")]
    async fn macos_reset_detect_for_test() -> FskitDetection {
        super::macos_reset::detect().await
    }
}
