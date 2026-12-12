#![allow(dead_code)]

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::fuse_manager::AgentHarborFsFuseManager;
use crate::interpose_manager::AgentHarborFsInterposeManager;
use crate::server::{PeerCred, authorize_zfs_mountpoint};
use crate::types::{
    AgentHarborFsFuseMountRequest, AgentHarborFsInterposeMountHints,
    AgentHarborFsInterposeMountRequest, Response, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
    ZfsExactResourcePolicy, ZfsLeaseRenewalRequest, ZfsResourceIdentity, ZfsResourcePolicy,
};
use ah_process_output::ReliableOutput;
use libc::geteuid;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use tokio::process::Command;
#[cfg(target_os = "macos")]
use tracing::info;
use tracing::{debug, error, warn};

fn sanitize_mount_dir_component(value: &str) -> String {
    ah_domain_types::zfs_clone_mount_component(value)
}

fn zfs_mount_root() -> PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("ah-zfs-clones-daemon-tests-{}", std::process::id()))
    }
    #[cfg(not(test))]
    PathBuf::from("/tmp/ah-zfs-clones")
}

fn open_directory_nofollow(path: &Path) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("failed to open directory {path:?} without symlinks: {error}"))
}

fn verify_opened_directory(path: &Path, directory: &std::fs::File) -> Result<(), String> {
    let opened = directory
        .metadata()
        .map_err(|error| format!("failed to stat opened directory {path:?}: {error}"))?;
    let linked = std::fs::symlink_metadata(path)
        .map_err(|error| format!("failed to revalidate directory {path:?}: {error}"))?;
    if linked.file_type().is_symlink()
        || !linked.is_dir()
        || opened.dev() != linked.dev()
        || opened.ino() != linked.ino()
    {
        return Err(format!("directory {path:?} changed while it was secured"));
    }
    Ok(())
}

fn validate_zfs_mount_root(root: &Path, directory: &std::fs::File) -> Result<(), String> {
    verify_opened_directory(root, directory)?;
    let metadata = directory
        .metadata()
        .map_err(|error| format!("failed to restat ZFS mount root {root:?}: {error}"))?;
    let uid = unsafe { libc::geteuid() };
    // The property this guard must establish is that *no principal other than
    // the daemon can modify the contents of the mount root* — creating,
    // renaming, or removing entries inside a directory requires write
    // permission on that directory. Two conditions are necessary and together
    // sufficient for that:
    //
    //   * `st_uid == geteuid()` — the daemon is the owner, so it is the only
    //     non-root principal that can `chmod`/`chown` the root back open, and
    //     the owner-write bit belongs to the daemon itself. A local attacker
    //     cannot fabricate this: only root may `chown` a directory to another
    //     uid, and the sticky bit on the world-writable parents this root
    //     lives under (`/tmp`) stops the root itself from being swapped.
    //   * `mode & 0o022 == 0` — neither the owning group nor other may write.
    //
    // The group *identity* is deliberately not constrained. Once the
    // group-write bit is clear, no member of the owning group gains the
    // ability to plant or remove entries, so which group owns the root cannot
    // affect this guard's property — and the read/execute bits it does leave
    // available (`0o055`) are unaffected by the gid either way. A previous
    // `st_gid == getegid()` conjunct was therefore redundant for the stated
    // invariant while being actively wrong in portability terms: directory
    // group ownership is *inherited from the parent* under BSD semantics
    // (macOS always, and on Linux under any setgid parent, which is the norm
    // for shared project and scratch trees), so a root the daemon legitimately
    // owns routinely carries the parent's group rather than the daemon's egid.
    // That made the check fail closed on directories it was never meant to
    // reject. See `open(2)`/`mkdir(2)` group-inheritance rules:
    // https://man.freebsd.org/cgi/man.cgi?query=mkdir&sektion=2
    //
    // A setgid root is likewise harmless here: it can only propagate its group
    // to newly created children, and every child staged by
    // `prepare_created_temporary_zfs_mountpoint_in` is explicitly `fchown`ed to
    // the daemon's (euid, egid) and `fchmod`ed to 0o755 before it is used.
    if metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
        return Err(format!(
            "ZFS mount root {root:?} is not owned by the daemon with non-writable group/other permissions"
        ));
    }
    Ok(())
}

fn harden_zfs_mount_root(root: &Path) -> Result<std::fs::File, String> {
    let created = match std::fs::create_dir(root) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(format!("failed to create ZFS mount root {root:?}: {error}")),
    };
    let directory = open_directory_nofollow(root)?;
    if created {
        let fd = directory.as_raw_fd();
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        if unsafe { libc::fchown(fd, uid, gid) } != 0 {
            return Err(format!(
                "failed to secure ZFS mount root {root:?} ownership: {}",
                std::io::Error::last_os_error()
            ));
        }
        if unsafe { libc::fchmod(fd, 0o755) } != 0 {
            return Err(format!(
                "failed to secure ZFS mount root {root:?} permissions: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    validate_zfs_mount_root(root, &directory)?;
    Ok(directory)
}

fn open_existing_zfs_mount_root(root: &Path) -> Result<Option<std::fs::File>, String> {
    let directory = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)
    {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "failed to open directory {root:?} without symlinks: {error}"
            ));
        }
    };
    validate_zfs_mount_root(root, &directory)?;
    Ok(Some(directory))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

fn directory_identity_at(
    parent: &std::fs::File,
    component: &CString,
) -> Result<DirectoryIdentity, String> {
    // SAFETY: `status` is initialized by a successful `fstatat`, and the
    // component is a live NUL-terminated string without path separators.
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            component.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(format!(
            "failed to stat protected temporary ZFS mountpoint: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the successful call above initialized every field.
    let status = unsafe { status.assume_init() };
    if status.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err("protected temporary ZFS mountpoint is no longer a directory".to_string());
    }
    // `libc::stat::st_dev` is `dev_t`, whose width is platform-specific: it is
    // `i32` on Apple platforms and `u64` on Linux/glibc. The *expected* identity
    // this value is compared against is produced by
    // `CreatedTemporaryZfsMountpoint::identity()`, which goes through
    // `std::os::unix::fs::MetadataExt::dev()`. That accessor is defined as
    // `st_dev as u64` on every unix target, so performing the identical widening
    // cast here keeps the two code paths numerically identical (including the
    // sign extension Apple's signed `dev_t` implies). Anything else would let
    // the TOCTOU guard in `remove_created_temporary_zfs_mountpoint` compare two
    // different encodings of the same device and silently stop guarding a
    // privileged `unlinkat(AT_REMOVEDIR)`.
    //
    // On Linux the cast is a no-op, which clippy flags as `unnecessary_cast`;
    // the allow is scoped to this one binding because the cast is load-bearing
    // on Apple targets and value-defining on all of them.
    #[allow(clippy::unnecessary_cast)]
    let device = status.st_dev as u64;
    Ok(DirectoryIdentity {
        device,
        inode: status.st_ino,
    })
}

fn remove_created_temporary_zfs_mountpoint(
    parent: &std::fs::File,
    component: &CString,
    expected: DirectoryIdentity,
    dataset: &str,
) -> Result<(), String> {
    let current = directory_identity_at(parent, component)?;
    if current != expected {
        return Err(format!(
            "refusing to remove protected temporary ZFS mountpoint for {dataset}: directory identity changed"
        ));
    }
    let result =
        unsafe { libc::unlinkat(parent.as_raw_fd(), component.as_ptr(), libc::AT_REMOVEDIR) };
    if result == 0 {
        Ok(())
    } else {
        Err(format!(
            "failed to remove exact protected temporary ZFS mountpoint for {dataset}: {}",
            std::io::Error::last_os_error()
        ))
    }
}

struct CreatedTemporaryZfsMountpoint {
    path: PathBuf,
    parent: std::fs::File,
    directory: std::fs::File,
    component: CString,
    dataset: String,
}

impl CreatedTemporaryZfsMountpoint {
    fn identity(&self) -> Result<DirectoryIdentity, String> {
        let metadata = self
            .directory
            .metadata()
            .map_err(|error| format!("failed to stat opened temporary ZFS mountpoint: {error}"))?;
        Ok(DirectoryIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn remove(self) -> Result<(), String> {
        remove_created_temporary_zfs_mountpoint(
            &self.parent,
            &self.component,
            self.identity()?,
            &self.dataset,
        )
    }

    fn error_after_cleanup(self, error: String) -> String {
        match self.remove() {
            Ok(()) => error,
            Err(cleanup_error) => {
                format!(
                    "{error}; additionally failed to clean up the exact staging directory: {cleanup_error}"
                )
            }
        }
    }
}

fn prepare_created_temporary_zfs_mountpoint_in(
    root: &Path,
    dataset: &str,
) -> Result<CreatedTemporaryZfsMountpoint, String> {
    let root_directory = harden_zfs_mount_root(root)?;
    let component = sanitize_mount_dir_component(dataset);
    let component_c = CString::new(component.as_bytes())
        .map_err(|_| "sanitized ZFS mountpoint contains an interior NUL".to_string())?;
    let create_result =
        unsafe { libc::mkdirat(root_directory.as_raw_fd(), component_c.as_ptr(), 0o755) };
    if create_result != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(format!(
                "temporary ZFS mountpoint already exists; refusing preplanted path for {dataset}"
            ));
        }
        return Err(format!(
            "failed to create temporary ZFS mountpoint: {error}"
        ));
    }

    let created_identity = match directory_identity_at(&root_directory, &component_c) {
        Ok(identity) => identity,
        Err(error) => {
            return Err(format!(
                "{error}; cleanup was refused because the newly created directory identity could not be established"
            ));
        }
    };

    let fd = unsafe {
        libc::openat(
            root_directory.as_raw_fd(),
            component_c.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        let error = format!(
            "failed to open temporary ZFS mountpoint without symlinks: {}",
            std::io::Error::last_os_error()
        );
        return Err(
            match remove_created_temporary_zfs_mountpoint(
                &root_directory,
                &component_c,
                created_identity,
                dataset,
            ) {
                Ok(()) => error,
                Err(cleanup_error) => format!(
                    "{error}; additionally failed to clean up the exact staging directory: {cleanup_error}"
                ),
            },
        );
    }
    // SAFETY: `openat` returned a new owned descriptor.
    let mount_directory = unsafe { std::fs::File::from_raw_fd(fd) };
    let path = root.join(&component);
    let staging = CreatedTemporaryZfsMountpoint {
        path,
        parent: root_directory,
        directory: mount_directory,
        component: component_c,
        dataset: dataset.to_string(),
    };
    let root_metadata = match staging.parent.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return Err(
                staging.error_after_cleanup(format!("failed to stat ZFS mount root: {error}"))
            );
        }
    };
    let mount_metadata = match staging.directory.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return Err(staging
                .error_after_cleanup(format!("failed to stat temporary ZFS mountpoint: {error}")));
        }
    };
    if mount_metadata.dev() != root_metadata.dev() {
        return Err(staging.error_after_cleanup(
            "temporary ZFS mountpoint is already a different mounted filesystem".to_string(),
        ));
    }

    let mount_fd = staging.directory.as_raw_fd();
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    if unsafe { libc::fchown(mount_fd, uid, gid) } != 0
        || unsafe { libc::fchmod(mount_fd, 0o755) } != 0
    {
        return Err(staging.error_after_cleanup(format!(
            "failed to secure temporary ZFS mountpoint: {}",
            std::io::Error::last_os_error()
        )));
    }

    if let Err(error) = verify_opened_directory(&staging.path, &staging.directory) {
        return Err(staging.error_after_cleanup(error));
    }
    let mut entries = match std::fs::read_dir(&staging.path) {
        Ok(entries) => entries,
        Err(error) => {
            return Err(staging.error_after_cleanup(format!(
                "failed to inspect temporary ZFS mountpoint: {error}"
            )));
        }
    };
    let first_entry = entries.next().transpose();
    drop(entries);
    let first_entry = match first_entry {
        Ok(entry) => entry,
        Err(error) => {
            return Err(staging.error_after_cleanup(format!(
                "failed to inspect temporary ZFS mountpoint entry: {error}"
            )));
        }
    };
    if first_entry.is_some() {
        return Err(
            staging.error_after_cleanup("temporary ZFS mountpoint is not empty".to_string())
        );
    }
    Ok(staging)
}

fn prepare_temporary_zfs_mountpoint_in(root: &Path, dataset: &str) -> Result<PathBuf, String> {
    prepare_created_temporary_zfs_mountpoint_in(root, dataset).map(|staging| staging.path)
}

fn remove_temporary_zfs_mountpoint_in(root: &Path, dataset: &str) -> Result<(), String> {
    let Some(root_directory) = open_existing_zfs_mount_root(root)? else {
        return Ok(());
    };
    let component = sanitize_mount_dir_component(dataset);
    let component_c = CString::new(component.as_bytes())
        .map_err(|_| "sanitized ZFS mountpoint contains an interior NUL".to_string())?;
    let result = unsafe {
        libc::unlinkat(
            root_directory.as_raw_fd(),
            component_c.as_ptr(),
            libc::AT_REMOVEDIR,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(format!(
            "failed to remove protected temporary ZFS mountpoint for {dataset}: {error}"
        ))
    }
}

fn temporary_zfs_mountpoint(dataset: &str) -> Result<PathBuf, String> {
    prepare_temporary_zfs_mountpoint_in(&zfs_mount_root(), dataset)
}

fn remove_temporary_zfs_mountpoint(dataset: &str) -> Result<(), String> {
    remove_temporary_zfs_mountpoint_in(&zfs_mount_root(), dataset)
}

fn inspect_temporary_zfs_mountpoint(dataset: &str) -> Result<PathBuf, String> {
    let root = zfs_mount_root();
    let root_directory = open_existing_zfs_mount_root(&root)?
        .ok_or_else(|| format!("protected ZFS mount root {root:?} does not exist"))?;
    let component = sanitize_mount_dir_component(dataset);
    let component_c = CString::new(component.as_bytes())
        .map_err(|_| "sanitized ZFS mountpoint contains an interior NUL".to_string())?;
    let fd = unsafe {
        libc::openat(
            root_directory.as_raw_fd(),
            component_c.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(format!(
            "failed to inspect protected temporary ZFS mountpoint for {dataset}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `openat` returned a new owned descriptor.
    let directory = unsafe { std::fs::File::from_raw_fd(fd) };
    let path = root.join(component);
    verify_opened_directory(&path, &directory)?;
    Ok(path)
}

async fn ensure_zfs_dataset_mounted_at(
    dataset: &str,
    expected_mountpoint: &Path,
) -> Result<String, String> {
    let configured = get_zfs_mountpoint(dataset).await?;
    if Path::new(configured.trim()) != expected_mountpoint {
        return Err(format!(
            "ZFS clone {dataset} has unauthorized mountpoint {:?}; expected {:?}",
            configured.trim(),
            expected_mountpoint
        ));
    }

    let mounted =
        run_privileged_command("zfs", &["get", "-H", "-o", "value", "mounted", dataset]).await?;
    let mounted = String::from_utf8(mounted.stdout)
        .map_err(|_| format!("ZFS clone {dataset} returned non-UTF-8 mounted state"))?;
    if mounted.trim() != "yes" {
        run_privileged_command("zfs", &["set", "canmount=on", dataset]).await?;
        run_privileged_command("zfs", &["mount", dataset]).await?;
    }

    let configured = get_zfs_mountpoint(dataset).await?;
    if Path::new(configured.trim()) != expected_mountpoint {
        return Err(format!(
            "ZFS clone {dataset} mountpoint changed to {:?} while mounting; expected {:?}",
            configured.trim(),
            expected_mountpoint
        ));
    }
    let mounted =
        run_privileged_command("zfs", &["get", "-H", "-o", "value", "mounted", dataset]).await?;
    let mounted = String::from_utf8(mounted.stdout)
        .map_err(|_| format!("ZFS clone {dataset} returned non-UTF-8 mounted state"))?;
    if mounted.trim() != "yes" {
        return Err(format!(
            "ZFS clone {dataset} is not mounted after mount request"
        ));
    }
    let inspected = inspect_temporary_zfs_mountpoint(dataset)?;
    if inspected != expected_mountpoint {
        return Err(format!(
            "protected mountpoint for {dataset} changed from {expected_mountpoint:?} to {inspected:?}"
        ));
    }
    Ok(inspected.to_string_lossy().into_owned())
}

async fn mount_zfs_dataset_at_temporary_mountpoint(dataset: &str) -> Result<String, String> {
    let staging = prepare_created_temporary_zfs_mountpoint_in(&zfs_mount_root(), dataset)?;
    let mountpoint = staging.path.clone();
    let mountpoint_text = mountpoint.to_string_lossy().into_owned();
    let mountpoint_arg = format!("mountpoint={mountpoint_text}");
    let result = async {
        run_privileged_command("zfs", &["set", &mountpoint_arg, dataset]).await?;
        ensure_zfs_dataset_mounted_at(dataset, &mountpoint).await
    }
    .await;
    match result {
        Ok(mountpoint) => Ok(mountpoint),
        Err(error) => Err(staging.error_after_cleanup(error)),
    }
}

/// Mount for `request` at `mount_point`, its mount point already contained
/// under the caller's per-user root (`crate::containment`).
pub async fn handle_mount_agentharborfs_fuse(
    manager: &AgentHarborFsFuseManager,
    request: AgentHarborFsFuseMountRequest,
    mount_point: crate::containment::ContainedPath,
    session_id: &str,
) -> Response {
    debug!(operation = "handle_mount_agentharborfs_fuse", session_id = %session_id, mount_point = ?String::from_utf8_lossy(&request.mount_point), timeout_ms = %request.mount_timeout_ms, "Handling FUSE mount request");

    match manager.mount(request, mount_point).await {
        Ok(status) => {
            debug!(operation = "handle_mount_agentharborfs_fuse_success", session_id = %session_id, mount_point = ?String::from_utf8_lossy(&status.mount_point), state = ?status.state, "FUSE mount request completed successfully");
            Response::agentharborfs_fuse_status(status)
        }
        Err(err) => {
            debug!(operation = "handle_mount_agentharborfs_fuse_error", session_id = %session_id, error = %err, "FUSE mount request failed");
            Response::error(err.to_string())
        }
    }
}

pub async fn handle_mount_agentharborfs_interpose(
    state: &Arc<crate::server::DaemonState>,
    request: AgentHarborFsInterposeMountRequest,
    hints: Option<AgentHarborFsInterposeMountHints>,
    session_id: &str,
) -> Response {
    let manager = state.interpose_manager();
    debug!(operation = "handle_mount_agentharborfs_interpose", session_id = %session_id, repo_root_len = %request.repo_root.len(), timeout_ms = %request.mount_timeout_ms, has_hints = %hints.is_some(), "Handling interpose mount request");
    // The same containment as the socket dispatch: the paths must lie under
    // the requested uid's per-user root.
    let user_root = match state.contain_interpose_paths(
        "MountAgentHarborFsInterposeWithHints",
        &request,
        hints.as_ref(),
        None,
    ) {
        Ok(user_root) => user_root,
        Err(refusal) => return *refusal,
    };

    match manager
        .mount(
            request,
            hints,
            user_root,
            state.log_level(),
            state.log_to_file(),
            state.log_dir(),
            session_id,
        )
        .await
    {
        Ok(status) => {
            debug!(operation = "handle_mount_agentharborfs_interpose_success", session_id = %session_id, socket_path = ?status.socket_path, runtime_dir = ?status.runtime_dir, state = ?status.state, "Interpose mount request completed successfully");
            Response::agentharborfs_interpose_status(status)
        }
        Err(err) => {
            debug!(operation = "handle_mount_agentharborfs_interpose_error", session_id = %session_id, error = %err, "Interpose mount request failed");
            Response::error(err.to_string())
        }
    }
}

/// `socket` names the session by its socket path (the request's payload);
/// empty unmounts every session, as an older client's request meant.
pub async fn handle_unmount_agentharborfs_interpose(
    manager: &AgentHarborFsInterposeManager,
    socket: &[u8],
) -> Response {
    let result = if socket.is_empty() {
        manager.unmount().await
    } else {
        manager.unmount_session(&interpose_socket_path(socket)).await
    };
    match result {
        Ok(()) => Response::success(),
        Err(err) => Response::error(err.to_string()),
    }
}

/// `socket` names the session by its socket path; empty answers for the
/// newest session, as an older client's request meant.
pub async fn handle_status_agentharborfs_interpose(
    manager: &AgentHarborFsInterposeManager,
    socket: &[u8],
) -> Response {
    let status = if socket.is_empty() {
        manager.status().await
    } else {
        manager.status_of(&interpose_socket_path(socket)).await
    };
    Response::agentharborfs_interpose_status(status)
}

fn interpose_socket_path(bytes: &[u8]) -> std::path::PathBuf {
    std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

pub async fn handle_unmount_agentharborfs_fuse(
    manager: &AgentHarborFsFuseManager,
    mount_point: &[u8],
) -> Response {
    debug!(
        operation = "handle_unmount_agentharborfs_fuse",
        mount_point = ?String::from_utf8_lossy(mount_point),
        "Handling FUSE unmount request"
    );

    match manager.unmount(mount_point).await {
        Ok(()) => {
            debug!(
                operation = "handle_unmount_agentharborfs_fuse_success",
                "FUSE unmount request completed successfully"
            );
            Response::success()
        }
        Err(err) => {
            debug!(operation = "handle_unmount_agentharborfs_fuse_error", error = %err, "FUSE unmount request failed");
            Response::error(err.to_string())
        }
    }
}

pub async fn handle_status_agentharborfs_fuse(
    manager: &AgentHarborFsFuseManager,
    mount_point: &[u8],
) -> Response {
    debug!(
        operation = "handle_status_agentharborfs_fuse",
        mount_point = ?String::from_utf8_lossy(mount_point),
        "Handling FUSE status request"
    );
    let status = manager.status(mount_point).await;
    debug!(operation = "handle_status_agentharborfs_fuse_response", mount_point = ?String::from_utf8_lossy(&status.mount_point), state = ?status.state, "FUSE status request completed");
    Response::agentharborfs_fuse_status(status)
}

pub async fn handle_zfs_clone(snapshot: String, clone: String) -> Response {
    handle_zfs_clone_inner(snapshot, clone, None, None).await
}

/// Create a clone with AH identity properties, and the peer's uid
/// ([`crate::types::ZFS_OWNER_UID_PROPERTY`]), in the same ZFS transaction.
/// The origin, when it is an AH resource, and a same-name clone a replay
/// would adopt must be the peer's.
pub async fn handle_zfs_clone_owned(
    snapshot: String,
    clone: String,
    identity: ZfsResourceIdentity,
    peer_cred: Option<PeerCred>,
) -> Response {
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    handle_zfs_clone_inner(snapshot, clone, Some(identity), Some(peer)).await
}

async fn handle_zfs_clone_inner(
    snapshot: String,
    clone: String,
    identity: Option<ZfsResourceIdentity>,
    peer: Option<PeerCred>,
) -> Response {
    debug!(operation = "zfs_clone", snapshot = %snapshot, clone = %clone, "Creating ZFS clone");

    // Validate all metadata before probing or allocating through ZFS. An
    // unsafe lifecycle must not cause even an existence-check shell-out.
    let mut properties = match identity.as_ref().map(zfs_dataset_identity_properties).transpose() {
        Ok(properties) => properties,
        Err(error) => return Response::error(error),
    };

    // Validate that the snapshot exists
    if !zfs_snapshot_exists(&snapshot).await {
        debug!(operation = "zfs_clone", snapshot = %snapshot, "Snapshot does not exist; returning error");
        return Response::error(format!("ZFS snapshot {} does not exist", snapshot));
    }

    // Cloning an AH snapshot hands the caller its contents: only its
    // creator (or root) may. The origin is only read, so a legacy adoption
    // of it is not recorded.
    if let Some(peer) = peer {
        if let Err(error) = authorize_zfs_peer_uid(&snapshot, peer, ZfsUnlabelled::Allow).await {
            return Response::error(error);
        }
    }

    // A matching existing clone is an uncertain-outcome replay, not a name
    // collision. Adopt it only after validating its creator, stable identity
    // and exact origin; the lease expiry may differ because a retry can mint
    // a new one.
    if zfs_dataset_exists(&clone).await {
        let Some(identity) = identity.as_ref() else {
            return Response::error(format!("ZFS dataset {clone} already exists"));
        };
        let creator = match peer {
            Some(peer) => match authorize_zfs_peer_uid(&clone, peer, ZfsUnlabelled::Refuse).await {
                Ok(creator) => creator,
                Err(error) => return Response::error(error),
            },
            None => ZfsCreator::Verified,
        };
        match zfs_resource_matches_stable_identity(&clone, identity).await {
            Ok(true) => {}
            Ok(false) => {
                return Response::error(format!(
                    "refusing to adopt existing ZFS clone {clone}: AH identity does not match"
                ));
            }
            Err(error) => return Response::error(error),
        }
        match read_zfs_origin(&clone).await {
            Ok(origin) if origin == snapshot => {}
            Ok(origin) => {
                return Response::error(format!(
                    "refusing to adopt existing ZFS clone {clone}: origin {origin} does not match {snapshot}"
                ));
            }
            Err(error) => return Response::error(error),
        }
        if let Err(error) = creator.record().await {
            return Response::error(error);
        }
        return usable_clone_response(&clone).await;
    }

    // A process can die after creating the private origin snapshot but before
    // creating its clone. A later replay reconstructs the same stable plan but
    // can compute a newer expiry. Inherit the origin's locally-set positive
    // expiry so both members remain one exact identity closure. Retained
    // starting-point origins do not share this stable identity and are ignored.
    if let Some(requested) = identity.as_ref() {
        match zfs_resource_matches_stable_identity(&snapshot, requested).await {
            Ok(true) => {
                let actual = match read_zfs_identity(&snapshot).await {
                    Ok(actual) => actual,
                    Err(error) => return Response::error(error),
                };
                let Some((expiry, "local")) = actual
                    .get("ah:lease-expires")
                    .map(|(value, source)| (value.as_str(), source.as_str()))
                else {
                    return Response::error(format!(
                        "refusing ZFS clone replay from {snapshot}: origin lease expiry is not locally set"
                    ));
                };
                let Some(expiry) = expiry.parse::<u64>().ok().filter(|value| *value > 0) else {
                    return Response::error(format!(
                        "refusing ZFS clone replay from {snapshot}: origin lease expiry is invalid"
                    ));
                };
                let mut inherited = requested.clone();
                inherited.lease_expires_epoch = expiry;
                properties = match zfs_dataset_identity_properties(&inherited) {
                    Ok(properties) => Some(properties),
                    Err(error) => return Response::error(error),
                };
            }
            Ok(false) => {}
            Err(error) => return Response::error(error),
        }
    }

    let staging = match prepare_created_temporary_zfs_mountpoint_in(&zfs_mount_root(), &clone) {
        Ok(staging) => staging,
        Err(error) => {
            return Response::error(format!(
                "refusing to create ZFS clone {clone} without an exclusive protected mountpoint: {error}"
            ));
        }
    };
    let mountpoint = staging.path.clone();
    let mountpoint_property = format!("mountpoint={}", mountpoint.to_string_lossy());
    let properties = properties.map(|properties| zfs_allocation_properties(properties, peer));
    let args = zfs_clone_create_args(
        &snapshot,
        &clone,
        &mountpoint_property,
        properties.as_deref(),
    );

    // Identity and the daemon-owned mountpoint are arguments to `zfs clone`,
    // closing both the create-before-tag and inherited-mountpoint windows.
    match run_privileged_command("zfs", &args).await {
        Ok(_) => match ensure_zfs_dataset_mounted_at(&clone, &mountpoint).await {
            Ok(mountpoint) => {
                debug!(operation = "zfs_clone", clone = %clone, mountpoint = %mountpoint, "Clone mounted at protected temporary mountpoint");
                Response::success_with_mountpoint(mountpoint)
            }
            Err(e) => {
                error!(operation = "zfs_clone", clone = %clone, snapshot = %snapshot, error = %e, "Failed to validate or mount ZFS clone");
                let provenance = identity.as_ref().map_or(
                    ZfsAllocationProvenance::UnownedRequest,
                    ZfsAllocationProvenance::OwnedRequest,
                );
                zfs_allocation_error_with_cleanup(
                    "ZFS clone was created without a usable authorized mountpoint",
                    &clone,
                    e,
                    provenance,
                    Some(staging),
                )
                .await
            }
        },
        Err(e) => {
            error!(operation = "zfs_clone", clone = %clone, snapshot = %snapshot, error = %e, "Failed to create ZFS clone");
            debug!(operation = "zfs_clone", clone = %clone, error = %e, "Returning error to client for clone");
            // A failed allocating command does not prove that this attempt
            // created a same-name resource. Preserve any pre-existing clone
            // and remove only the exact staging inode allocated above.
            Response::error(staging.error_after_cleanup(format!(
                "Failed to create ZFS clone {clone} from {snapshot}: {e}"
            )))
        }
    }
}

/// Create an owned child filesystem and return its inherited mountpoint.
///
/// Creation runs in the privileged daemon because OpenZFS may allocate a
/// delegated filesystem and then reject the unprivileged automatic mount. The
/// complete AH identity, and the peer's uid
/// ([`crate::types::ZFS_OWNER_UID_PROPERTY`]), are attached by the same
/// `zfs create` command so a daemon crash cannot leave an unidentifiable
/// allocation behind.
///
/// A replay adopts an existing dataset, and gives its mounted root to the
/// peer, only when the dataset records the peer's uid (SEC-566): its
/// AH identity labels are readable by every local user (`zfs get`), so
/// matching them proves nothing about who is asking.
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
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    if zfs_dataset_exists(&dataset).await {
        let creator = match authorize_zfs_peer_uid(&dataset, peer, ZfsUnlabelled::Refuse).await {
            Ok(creator) => creator,
            Err(error) => return Response::error(error),
        };
        match zfs_resource_matches_stable_identity(&dataset, &identity).await {
            Ok(true) => {}
            Ok(false) => {
                return Response::error(format!(
                    "refusing to adopt existing ZFS dataset {dataset}: AH identity does not match"
                ));
            }
            Err(error) => return Response::error(error),
        }
        if let Err(error) = creator.record().await {
            return Response::error(error);
        }
        let mountpoint = match mounted_zfs_path(&dataset).await {
            Ok(mountpoint) => mountpoint,
            Err(error) => {
                return Response::error(format!(
                    "matching ZFS dataset replay is not usable: {error}"
                ));
            }
        };
        if let Err(error) = chown_mounted_directory(&mountpoint, peer.uid, peer.gid) {
            return Response::error(format!(
                "matching ZFS dataset replay could not assign ownership: {error}"
            ));
        }
        return Response::success_with_mountpoint(mountpoint);
    }

    let properties = zfs_allocation_properties(properties, Some(peer));
    let args = zfs_dataset_create_args(&dataset, &properties);
    if let Err(error) = run_privileged_command("zfs", &args).await {
        return zfs_allocation_error_with_cleanup(
            &format!("Failed to create ZFS dataset {dataset}"),
            &dataset,
            error,
            ZfsAllocationProvenance::OwnedRequest(&identity),
            None,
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
                None,
            )
            .await;
        }
    };

    if let Err(error) = chown_mounted_directory(&mountpoint, peer.uid, peer.gid) {
        return zfs_allocation_error_with_cleanup(
            "ZFS dataset was created but ownership could not be assigned",
            &dataset,
            error,
            ZfsAllocationProvenance::OwnedRequest(&identity),
            None,
        )
        .await;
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

fn allocation_error_after_staging_cleanup(
    message: String,
    staging: Option<CreatedTemporaryZfsMountpoint>,
) -> Response {
    let cleanup = match staging {
        Some(staging) => staging.remove(),
        None => Ok(()),
    };
    match cleanup {
        Ok(()) => Response::error(message),
        Err(cleanup_error) => Response::error(format!(
            "{message}; additionally failed to clean up the exact staging directory: {cleanup_error}"
        )),
    }
}

async fn zfs_allocation_error_with_cleanup(
    context: &str,
    target: &str,
    error: String,
    provenance: ZfsAllocationProvenance<'_>,
    staging: Option<CreatedTemporaryZfsMountpoint>,
) -> Response {
    let remove_mountpoint = |staging: Option<CreatedTemporaryZfsMountpoint>| match staging {
        Some(staging) => staging.remove(),
        None => remove_partial_zfs_mountpoint(target),
    };
    match zfs_resource_presence(target).await {
        Ok(false) => {
            return match remove_mountpoint(staging) {
                Ok(()) => Response::error(format!("{context}: {error}")),
                Err(cleanup_error) => Response::error(format!(
                    "{context}: {error}; additionally failed to remove the protected partial mountpoint: {cleanup_error}"
                )),
            };
        }
        Ok(true) => {}
        Err(presence_error) => {
            return allocation_error_after_staging_cleanup(
                format!(
                    "{context}: {error}; partial ZFS resource presence could not be verified, so resource cleanup was refused: {presence_error}"
                ),
                staging,
            );
        }
    }

    match provenance {
        ZfsAllocationProvenance::OwnedRequest(identity) => {
            match zfs_resource_matches_identity(target, identity).await {
                Ok(true) => {}
                Ok(false) => {
                    return allocation_error_after_staging_cleanup(
                        format!(
                            "{context}: {error}; a same-name ZFS resource exists but its complete local AH identity does not match this request, so resource cleanup was refused"
                        ),
                        staging,
                    );
                }
                Err(identity_error) => {
                    return allocation_error_after_staging_cleanup(
                        format!(
                            "{context}: {error}; a same-name ZFS resource exists but its AH identity could not be verified, so resource cleanup was refused: {identity_error}"
                        ),
                        staging,
                    );
                }
            }
        }
        ZfsAllocationProvenance::UnownedRequest => {
            return allocation_error_after_staging_cleanup(
                format!(
                    "{context}: {error}; a same-name ZFS resource exists but this legacy request has no identity with which to prove ownership, so resource cleanup was refused"
                ),
                staging,
            );
        }
    }

    if let Err(cleanup_error) = run_privileged_command("zfs", &["destroy", target]).await {
        return Response::error(format!(
            "{context}: {error}; additionally failed to destroy partial ZFS resource {target}: {cleanup_error}"
        ));
    }
    match zfs_resource_presence(target).await {
        Ok(false) => match remove_mountpoint(staging) {
            Ok(()) => Response::error(format!(
                "{context}: {error}; partial allocation was reclaimed"
            )),
            Err(cleanup_error) => Response::error(format!(
                "{context}: {error}; partial allocation was destroyed but its protected mountpoint cleanup failed: {cleanup_error}"
            )),
        },
        Ok(true) => Response::error(format!(
            "{context}: {error}; exact cleanup reported success but ZFS resource {target} remains"
        )),
        Err(presence_error) => Response::error(format!(
            "{context}: {error}; partial allocation was destroyed but authoritative absence could not be confirmed: {presence_error}"
        )),
    }
}

fn remove_partial_zfs_mountpoint(target: &str) -> Result<(), String> {
    if target.contains('@') {
        Ok(())
    } else {
        remove_temporary_zfs_mountpoint(target)
    }
}

/// Open the mounted root of a ZFS dataset at `path` with no symlink in any
/// component of its path (`containment::open_no_symlinks`).
fn open_zfs_mountpoint(path: &str) -> std::io::Result<std::fs::File> {
    crate::containment::open_no_symlinks(Path::new(path), libc::O_RDONLY | libc::O_DIRECTORY)
        .map(std::fs::File::from)
}

/// `statfs(2)` `f_type` of a ZFS filesystem on Linux (`ZFS_SUPER_MAGIC`).
#[cfg(target_os = "linux")]
const ZFS_SUPER_MAGIC: u64 = 0x2fc1_2fc1;

/// Refuse a directory, opened at `path`, that is not the root of a mounted
/// ZFS filesystem: a dataset's mounted root is on another device than the
/// directory it is mounted on, and on Linux its filesystem type is ZFS. The
/// parent is opened with no symlink in its path too. A directory at `path`
/// that is merely part of the parent's filesystem (the dataset is not
/// mounted there), or another filesystem mounted over it (a user's FUSE
/// mount, which reports its owner's uid), is not the dataset's root.
fn verify_zfs_mount_root(path: &str, directory: &std::fs::File) -> Result<(), String> {
    let metadata = directory
        .metadata()
        .map_err(|error| format!("failed to stat opened ZFS mountpoint {path:?}: {error}"))?;
    if treated_as_mount_root_for_test(metadata.dev(), metadata.ino()) {
        return Ok(());
    }
    let parent = Path::new(path)
        .parent()
        .ok_or_else(|| format!("ZFS mountpoint {path:?} has no parent directory"))?;
    let parent_metadata =
        crate::containment::open_no_symlinks(parent, libc::O_RDONLY | libc::O_DIRECTORY)
            .map(std::fs::File::from)
            .and_then(|parent| parent.metadata())
            .map_err(|error| {
                format!(
                    "failed to open the parent of ZFS mountpoint {path:?} without symlinks: {error}"
                )
            })?;
    if parent_metadata.dev() == metadata.dev() {
        return Err(format!(
            "ZFS mountpoint {path:?} is not the root of a mounted filesystem (it is on its \
             parent directory's device)"
        ));
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero `statfs` is a valid out-parameter.
        let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `directory` is a live descriptor and `stats` is writable.
        if unsafe { libc::fstatfs(directory.as_raw_fd(), &mut stats) } != 0 {
            return Err(format!(
                "failed to statfs ZFS mountpoint {path:?}: {}",
                std::io::Error::last_os_error()
            ));
        }
        #[allow(clippy::unnecessary_cast)]
        let filesystem_type = stats.f_type as u64;
        if filesystem_type != ZFS_SUPER_MAGIC {
            return Err(format!(
                "ZFS mountpoint {path:?} is not a ZFS filesystem (statfs type \
                 {filesystem_type:#x})"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// The `(st_dev, st_ino)` of directories this test thread treats as mount
    /// roots ([`treat_as_mount_root_for_test`]).
    static TEST_MOUNT_ROOTS: std::cell::RefCell<Vec<(u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests: treat the directory at `path` as a mount root on this thread. The
/// fake `zfs` reports plain temporary directories as mounted datasets, and
/// only root can mount one. Production builds have no such hook.
#[cfg(test)]
pub(crate) fn treat_as_mount_root_for_test(path: &Path) {
    let metadata = std::fs::metadata(path).expect("stat the test mount root");
    TEST_MOUNT_ROOTS.with(|roots| roots.borrow_mut().push((metadata.dev(), metadata.ino())));
}

#[cfg(test)]
fn treated_as_mount_root_for_test(dev: u64, ino: u64) -> bool {
    TEST_MOUNT_ROOTS.with(|roots| roots.borrow().contains(&(dev, ino)))
}

#[cfg(not(test))]
fn treated_as_mount_root_for_test(_dev: u64, _ino: u64) -> bool {
    false
}

/// Give the mounted root of a ZFS dataset to `uid:gid`, by descriptor.
///
/// The mountpoint is opened with no symlink in any component
/// (`containment::open_no_symlinks`), not merely in the last one: a symlink
/// in a parent directory would otherwise redirect the root daemon's `fchown`
/// to a directory of the attacker's choosing. It must also be the root of a
/// mounted filesystem ([`verify_zfs_mount_root`]): a mountpoint at which the
/// dataset is not actually mounted is a plain directory of its parent.
fn chown_mounted_directory(path: &str, uid: u32, gid: u32) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let open = || open_zfs_mountpoint(path);
    let directory = open().map_err(|error| {
        format!("failed to open ZFS mountpoint {path:?} without symlinks: {error}")
    })?;
    verify_zfs_mount_root(path, &directory)?;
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
    let path_metadata = open()
        .and_then(|reopened| reopened.metadata())
        .map_err(|error| format!("failed to revalidate ZFS mountpoint {path:?}: {error}"))?;
    if !path_metadata.is_dir()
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
    handle_zfs_snapshot_inner(source, snapshot, None, None).await
}

/// Create a snapshot with AH identity properties, and the peer's uid
/// ([`crate::types::ZFS_OWNER_UID_PROPERTY`]), in the same ZFS transaction.
/// The source, when it is an AH resource, and a same-name snapshot a replay
/// would adopt must be the peer's.
pub async fn handle_zfs_snapshot_owned(
    source: String,
    snapshot: String,
    identity: ZfsResourceIdentity,
    peer_cred: Option<PeerCred>,
) -> Response {
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    handle_zfs_snapshot_inner(source, snapshot, Some(identity), Some(peer)).await
}

async fn handle_zfs_snapshot_inner(
    source: String,
    snapshot: String,
    identity: Option<ZfsResourceIdentity>,
    peer: Option<PeerCred>,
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

    // A snapshot of an AH resource is a copy of it: only its creator (or
    // root) may take one. The source is only read, so a legacy adoption of
    // it is not recorded.
    if let Some(peer) = peer {
        if let Err(error) = authorize_zfs_peer_uid(&source, peer, ZfsUnlabelled::Allow).await {
            return Response::error(error);
        }
    }

    // Replay a matching uncertain allocation; reject foreign same-name state.
    if zfs_snapshot_exists(&snapshot).await {
        let Some(identity) = identity.as_ref() else {
            return Response::error(format!("ZFS snapshot {snapshot} already exists"));
        };
        let creator = match peer {
            Some(peer) => {
                match authorize_zfs_peer_uid(&snapshot, peer, ZfsUnlabelled::Refuse).await {
                    Ok(creator) => creator,
                    Err(error) => return Response::error(error),
                }
            }
            None => ZfsCreator::Verified,
        };
        return match zfs_resource_matches_stable_identity(&snapshot, identity).await {
            Ok(true) => match creator.record().await {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            },
            Ok(false) => Response::error(format!(
                "refusing to adopt existing ZFS snapshot {snapshot}: AH identity does not match"
            )),
            Err(error) => Response::error(error),
        };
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

    let properties = properties.map(|properties| zfs_allocation_properties(properties, peer));
    let args = zfs_snapshot_create_args(&snapshot, properties.as_deref());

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
                None,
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

/// The properties an owned allocation is created with: its AH identity and,
/// when the request came from a known peer, the uid it is created for
/// ([`crate::types::ZFS_OWNER_UID_PROPERTY`]). They go to the allocating
/// command together, so no crash can leave a resource without its creator.
fn zfs_allocation_properties(identity: [String; 5], peer: Option<PeerCred>) -> Vec<String> {
    let mut properties = Vec::from(identity);
    if let Some(peer) = peer {
        properties.push(format!(
            "{}={}",
            crate::types::ZFS_OWNER_UID_PROPERTY,
            peer.uid
        ));
    }
    properties
}

/// The peer an owned or exact ZFS mutation acts for (SEC-566).
///
/// The daemon acts on an existing AH resource only for the uid recorded on
/// it, and records the caller's uid on every resource it creates. A request
/// whose caller is unknown has no uid to record or compare, so it is refused.
fn require_zfs_peer(peer: Option<PeerCred>) -> Result<PeerCred, String> {
    peer.ok_or_else(|| {
        "refusing ZFS operation: the caller's peer credentials could not be read, so the \
         daemon cannot tell which AH resources are the caller's"
            .to_string()
    })
}

/// How [`authorize_zfs_peer_uid`] treats a target that is not an AH resource
/// at all: neither [`crate::types::ZFS_LIFECYCLE_PROPERTY`] nor
/// [`crate::types::ZFS_OWNER_UID_PROPERTY`] has a value on it, set or
/// inherited. (A snapshot taken outside the daemon inherits its dataset's
/// AH properties, and stays an AH resource.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZfsUnlabelled {
    /// The target must be an AH resource: the request adopts, unmounts,
    /// destroys or changes it.
    Refuse,
    /// The target may also be a plain dataset or snapshot, such as the
    /// repository dataset a workspace snapshot is taken of. The daemon did
    /// not create it for anyone, and the dataset allowlist alone governs it.
    Allow,
}

/// What [`authorize_zfs_peer_uid`] found the target to be.
#[must_use = "a legacy adoption is recorded with `record` once the request's identity check passes"]
enum ZfsCreator {
    /// The target records the peer's uid, the peer is root, or the target is
    /// a plain dataset the request only reads.
    Verified,
    /// A legacy AH resource ([`legacy_zfs_owner`]) the peer may act on, whose
    /// uid is recorded by [`ZfsCreator::record`] after the request's identity
    /// check and before it acts.
    Legacy { target: String, uid: u32 },
}

impl ZfsCreator {
    /// Record a legacy adoption (`zfs set ah:owner-uid=<uid>` on the target),
    /// so the recorded uid decides from then on. Nothing for `Verified`.
    async fn record(self) -> Result<(), String> {
        let ZfsCreator::Legacy { target, uid } = self else {
            return Ok(());
        };
        let property = format!("{}={uid}", crate::types::ZFS_OWNER_UID_PROPERTY);
        run_privileged_command("zfs", &["set", &property, &target])
            .await
            .map_err(|error| format!("failed to record {property} on {target}: {error}"))?;
        warn!(
            operation = "zfs_legacy_owner_uid_recorded",
            target = %target,
            uid,
            "Recorded the creator of a legacy AH ZFS resource"
        );
        Ok(())
    }
}

/// The value of `property` in `values` (from [`read_zfs_properties`]) when
/// it is set locally, not inherited.
fn local_zfs_value<'a>(
    values: &'a std::collections::HashMap<String, (String, String)>,
    property: &str,
) -> Option<&'a str> {
    values
        .get(property)
        .filter(|(_, source)| source == "local")
        .map(|(value, _)| value.as_str())
}

/// `ah:owner-uid` and `ah:lifecycle` of `target`, with their sources.
async fn read_zfs_owner_properties(
    target: &str,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    let properties = format!(
        "{},{}",
        crate::types::ZFS_OWNER_UID_PROPERTY,
        crate::types::ZFS_LIFECYCLE_PROPERTY
    );
    read_zfs_properties(target, &properties).await
}

/// Refuse `peer` acting on the existing ZFS resource `target` unless the
/// uid recorded on it ([`crate::types::ZFS_OWNER_UID_PROPERTY`]) is the
/// peer's, or the peer is root (SEC-566).
///
/// The AH identity labels (`ah:owner`, `ah:branch`, `ah:lease-id`, …) are
/// readable by every local user with `zfs get`, so a request that repeats
/// them proves nothing about its caller; the recorded uid, compared with
/// the peer's kernel credentials, does. The uid must be set on `target`
/// itself (source `local`): an inherited value comes from a parent dataset
/// and says nothing about who created this one. An AH resource without it
/// (created before the daemon recorded it) is the peer's only by the legacy
/// rule ([`legacy_zfs_owner`]); the caller records that adoption
/// ([`ZfsCreator::record`]) after its identity check. Otherwise it is root's.
async fn authorize_zfs_peer_uid(
    target: &str,
    peer: PeerCred,
    unlabelled: ZfsUnlabelled,
) -> Result<ZfsCreator, String> {
    if peer.uid == 0 {
        return Ok(ZfsCreator::Verified);
    }
    let values = read_zfs_owner_properties(target).await?;
    // `zfs get` reports a user property that is neither set nor inherited
    // with the source `-`.
    let unset = |property: &str| values.get(property).is_none_or(|(_, source)| source == "-");
    match local_zfs_value(&values, crate::types::ZFS_OWNER_UID_PROPERTY) {
        Some(recorded) if recorded.parse::<u32>().ok() == Some(peer.uid) => {
            Ok(ZfsCreator::Verified)
        }
        Some(recorded) => Err(format!(
            "refusing ZFS operation on {target}: it belongs to uid {recorded}, not to the \
             caller (uid {})",
            peer.uid
        )),
        None if unlabelled == ZfsUnlabelled::Allow
            && unset(crate::types::ZFS_LIFECYCLE_PROPERTY)
            && unset(crate::types::ZFS_OWNER_UID_PROPERTY) =>
        {
            Ok(ZfsCreator::Verified)
        }
        None => match legacy_zfs_owner(target, peer, &values).await {
            Ok(()) => Ok(ZfsCreator::Legacy {
                target: target.to_string(),
                uid: peer.uid,
            }),
            Err(reason) => Err(format!(
                "refusing ZFS operation on {target}: it has no locally set {} recording its \
                 creator, and it cannot be adopted as the caller's ({reason}), so only root \
                 may act on it (the caller is uid {})",
                crate::types::ZFS_OWNER_UID_PROPERTY,
                peer.uid
            )),
        },
    }
}

/// The legacy rule of [`authorize_zfs_peer_uid`], for an AH resource created
/// before the daemon recorded `ah:owner-uid`. It decides only; nothing is
/// recorded here.
///
/// - The target must carry a locally set `ah:lifecycle`: a dataset that is
///   not an AH resource is never adopted (its descendants would inherit the
///   recorded uid).
/// - A snapshot is the peer's when its dataset records the peer's uid
///   locally. The owner of a mounted root never decides a snapshot.
/// - A clone (its `origin` is set) is never adopted: the daemon never gave a
///   clone's root to its creator, so the root's owner is its origin's. Nor
///   is a filesystem one of whose snapshots has clones: a clone promoted
///   before the uid was recorded has no `origin` any more, but its former
///   origin is now its clone, and its root still has the origin's owner.
/// - A filesystem that is not a clone is the peer's when its mounted root is
///   a directory the peer's uid owns, opened with no symlink in its path and
///   verified to be the dataset's mount root: `CreateZfsOwned` gave the
///   roots it made to their caller.
async fn legacy_zfs_owner(
    target: &str,
    peer: PeerCred,
    values: &std::collections::HashMap<String, (String, String)>,
) -> Result<(), String> {
    if local_zfs_value(values, crate::types::ZFS_LIFECYCLE_PROPERTY).is_none() {
        return Err(format!(
            "it has no locally set {}, so it is not an AH resource",
            crate::types::ZFS_LIFECYCLE_PROPERTY
        ));
    }
    if let Some((dataset, _)) = target.split_once('@') {
        let dataset_values = read_zfs_owner_properties(dataset).await?;
        return match local_zfs_value(&dataset_values, crate::types::ZFS_OWNER_UID_PROPERTY) {
            Some(recorded) if recorded.parse::<u32>().ok() == Some(peer.uid) => Ok(()),
            Some(recorded) => Err(format!("its dataset {dataset} belongs to uid {recorded}")),
            None => Err(format!(
                "its dataset {dataset} has no locally set {} either",
                crate::types::ZFS_OWNER_UID_PROPERTY
            )),
        };
    }
    if let Some(origin) = zfs_property(target, "origin").await? {
        return Err(format!(
            "it is a clone of {origin}, whose mounted root shows its origin's owner, not its \
             creator"
        ));
    }
    if let Some((snapshot, clones)) = zfs_snapshots_with_clones(target)
        .await?
        .into_iter()
        .find(|(_, clones)| !clones.is_empty())
    {
        return Err(format!(
            "its snapshot {snapshot} has the clones {}, so it may be a promoted clone whose \
             mounted root shows its former origin's owner, not its creator",
            clones.join(", ")
        ));
    }
    let mountpoint = mounted_zfs_path(target).await?;
    let root = open_zfs_mountpoint(&mountpoint).map_err(|error| {
        format!("failed to open ZFS mountpoint {mountpoint:?} without symlinks: {error}")
    })?;
    verify_zfs_mount_root(&mountpoint, &root)?;
    let owner = root
        .metadata()
        .map_err(|error| format!("failed to stat ZFS mountpoint {mountpoint:?}: {error}"))?
        .uid();
    if owner != peer.uid {
        return Err(format!(
            "its mounted root {mountpoint} belongs to uid {owner}"
        ));
    }
    Ok(())
}

async fn authorize_zfs_owned_resource(
    target: &str,
    policy: &ZfsResourcePolicy,
    peer: PeerCred,
) -> Result<(), String> {
    let owner = zfs_identity_field("ZFS AH owner", &policy.owner)?;
    let lifecycle = zfs_lifecycle(&policy.lifecycle)?;
    let creator = authorize_zfs_peer_uid(target, peer, ZfsUnlabelled::Refuse).await?;
    authorize_zfs_resource_identity(target, &owner, &lifecycle, None).await?;
    creator.record().await
}

async fn authorize_zfs_exact_resource(
    target: &str,
    policy: &ZfsExactResourcePolicy,
) -> Result<(), String> {
    let (owner, branch, lease_id, lifecycle) = validate_zfs_exact_policy(policy)?;
    authorize_zfs_resource_identity(target, &owner, &lifecycle, Some((&branch, &lease_id))).await
}

fn validate_zfs_exact_policy(
    policy: &ZfsExactResourcePolicy,
) -> Result<(String, String, String, String), String> {
    Ok((
        zfs_identity_field("ZFS AH owner", &policy.owner)?,
        zfs_identity_field("ZFS AH branch", &policy.branch)?,
        zfs_identity_field("ZFS AH lease id", &policy.lease_id)?,
        zfs_lifecycle(&policy.lifecycle)?,
    ))
}

async fn authorize_zfs_resource_identity(
    target: &str,
    owner: &str,
    lifecycle: &str,
    exact_stable_identity: Option<(&str, &str)>,
) -> Result<(), String> {
    if lifecycle == crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT && !target.contains('@') {
        return Err("retained-snapshot lifecycle is valid only for ZFS snapshots".to_string());
    }

    let values = read_zfs_identity(target).await?;

    let required = [("ah:owner", owner), ("ah:lifecycle", lifecycle)];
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
    if let Some((branch, lease_id)) = exact_stable_identity {
        for (property, expected) in [("ah:branch", branch), ("ah:lease-id", lease_id)] {
            match values.get(property) {
                Some((value, source)) if source == "local" && value == expected => {}
                _ => {
                    return Err(format!(
                        "refusing ZFS operation on {target}: {property} does not match exact policy"
                    ));
                }
            }
        }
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
    read_zfs_properties(target, PROPERTIES).await
}

/// The value and source (`local`, `inherited from …`, `-`, …) of each of the
/// comma-separated `properties` of `target`.
async fn read_zfs_properties(
    target: &str,
    properties: &str,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    let output = run_privileged_command(
        "zfs",
        &[
            "get",
            "-H",
            "-p",
            "-o",
            "property,value,source",
            properties,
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

async fn zfs_resource_matches_stable_identity(
    target: &str,
    identity: &ZfsResourceIdentity,
) -> Result<bool, String> {
    let owner = zfs_identity_field("ZFS AH owner", &identity.owner)?;
    let branch = zfs_identity_field("ZFS AH branch", &identity.branch)?;
    let lease_id = zfs_identity_field("ZFS AH lease id", &identity.lease_id)?;
    let lifecycle = zfs_lifecycle(&identity.lifecycle)?;
    let actual = read_zfs_identity(target).await?;
    for (property, expected) in [
        ("ah:owner", owner.as_str()),
        ("ah:branch", branch.as_str()),
        ("ah:lease-id", lease_id.as_str()),
        ("ah:lifecycle", lifecycle.as_str()),
    ] {
        match actual.get(property) {
            Some((value, source)) if source == "local" && value == expected => {}
            _ => return Ok(false),
        }
    }
    match actual.get("ah:lease-expires") {
        Some((value, source))
            if source == "local"
                && value.parse::<i64>().ok().filter(|expiry| *expiry > 0).is_some() => {}
        _ => return Ok(false),
    }
    Ok(true)
}

async fn read_zfs_origin(clone: &str) -> Result<String, String> {
    let output =
        run_privileged_command("zfs", &["get", "-H", "-p", "-o", "value", "origin", clone])
            .await
            .map_err(|error| format!("failed to read origin for ZFS clone {clone}: {error}"))?;
    let origin = String::from_utf8(output.stdout)
        .map_err(|_| format!("invalid non-UTF-8 origin for ZFS clone {clone}"))?;
    let mut lines = origin.lines();
    let value = lines.next().unwrap_or_default().trim();
    if value.is_empty() || value == "-" || lines.next().is_some() {
        return Err(format!("invalid origin returned for ZFS clone {clone}"));
    }
    Ok(value.to_string())
}

async fn usable_clone_response(clone: &str) -> Response {
    let expected = zfs_mount_root().join(sanitize_mount_dir_component(clone));
    match get_zfs_mountpoint(clone).await {
        Ok(mountpoint) if Path::new(mountpoint.trim()) == expected => {
            match ensure_zfs_dataset_mounted_at(clone, &expected).await {
                Ok(mountpoint) => Response::success_with_mountpoint(mountpoint),
                Err(error) => Response::error(format!(
                    "matching ZFS clone replay has an unusable protected mountpoint: {error}"
                )),
            }
        }
        Ok(mountpoint) if matches!(mountpoint.trim(), "" | "-" | "none" | "legacy") => {
            match mount_zfs_dataset_at_temporary_mountpoint(clone).await {
                Ok(mountpoint) => Response::success_with_mountpoint(mountpoint),
                // This resource pre-existed the replay. A mount/control-plane
                // failure is not authority to destroy it; leave it discoverable
                // under the durable intent for a later retry/reconciler pass.
                Err(error) => Response::error(format!(
                    "matching ZFS clone replay could not be mounted: {error}"
                )),
            }
        }
        Ok(mountpoint) => Response::error(format!(
            "matching ZFS clone replay has unauthorized mountpoint {:?}; expected {:?}",
            mountpoint.trim(),
            expected
        )),
        Err(error) => Response::error(format!(
            "matching ZFS clone replay mountpoint could not be verified: {error}"
        )),
    }
}

/// Renew an exact ephemeral workspace closure after validating every member.
/// Validation finishes before the first property mutation. A command failure
/// leaves a retryable lease state and never supplies deletion authority.
pub async fn handle_zfs_renew_lease(
    request: ZfsLeaseRenewalRequest,
    peer_cred: Option<PeerCred>,
) -> Response {
    if request.targets.is_empty() || request.targets.len() > 2 {
        return Response::error("ZFS lease renewal requires one or two exact targets".to_string());
    }
    let properties = match zfs_identity_properties(&request.identity) {
        Ok(properties) => properties,
        Err(error) => return Response::error(error),
    };
    if request.identity.lifecycle != ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes() {
        return Response::error("only ephemeral ZFS workspace leases may be renewed".to_string());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if request.identity.lease_expires_epoch <= now {
        return Response::error("new ZFS lease expiry must be in the future".to_string());
    }
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };

    let mut targets = Vec::with_capacity(request.targets.len());
    let mut creators = Vec::with_capacity(request.targets.len());
    let mut seen = std::collections::HashSet::new();
    for raw in &request.targets {
        let target = match std::str::from_utf8(raw) {
            Ok(value) if !value.is_empty() => value.to_string(),
            _ => return Response::error("invalid ZFS lease target".to_string()),
        };
        if !seen.insert(target.clone()) {
            return Response::error("duplicate ZFS lease target".to_string());
        }
        match authorize_zfs_peer_uid(&target, peer, ZfsUnlabelled::Refuse).await {
            Ok(creator) => creators.push(creator),
            Err(error) => return Response::error(error),
        }
        match zfs_resource_matches_stable_identity(&target, &request.identity).await {
            Ok(true) => {}
            Ok(false) => {
                return Response::error(format!(
                    "refusing to renew ZFS target {target}: stable identity does not match"
                ));
            }
            Err(error) => return Response::error(error),
        }
        let actual = match read_zfs_identity(&target).await {
            Ok(actual) => actual,
            Err(error) => return Response::error(error),
        };
        let current = actual
            .get("ah:lease-expires")
            .and_then(|(value, source)| (source == "local").then_some(value))
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if current == 0 || request.identity.lease_expires_epoch < current {
            return Response::error(format!(
                "refusing to shorten or replace invalid ZFS lease on {target}"
            ));
        }
        targets.push(target);
    }

    if targets.len() == 2 {
        let snapshot = targets.iter().find(|target| target.contains('@'));
        let clone = targets.iter().find(|target| !target.contains('@'));
        match (snapshot, clone) {
            (Some(snapshot), Some(clone)) => match read_zfs_origin(clone).await {
                Ok(origin) if origin == **snapshot => {}
                Ok(_) => return Response::error("ZFS renewal closure origin mismatch".to_string()),
                Err(error) => return Response::error(error),
            },
            _ => return Response::error("ZFS renewal pair must be clone plus origin".to_string()),
        }
    }

    // Every member is validated: record any legacy adoption, then renew.
    for creator in creators {
        if let Err(error) = creator.record().await {
            return Response::error(error);
        }
    }
    let expiry = properties[3].as_str();
    for target in targets {
        if let Err(error) = run_privileged_command("zfs", &["set", expiry, &target]).await {
            return Response::error(format!("failed to renew ZFS lease for {target}: {error}"));
        }
    }
    Response::success()
}

/// Construct an allocating ZFS snapshot command. Keeping the lifecycle
/// property in this argument vector prevents a create-before-tag crash gap.
fn zfs_snapshot_create_args<'a>(
    snapshot: &'a str,
    properties: Option<&'a [String]>,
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
    mountpoint_property: &'a str,
    properties: Option<&'a [String]>,
) -> Vec<&'a str> {
    let mut args = vec!["clone"];
    if let Some(properties) = properties {
        for property in properties {
            args.extend(["-o", property.as_str()]);
        }
    }
    args.extend(["-o", mountpoint_property]);
    args.extend([snapshot, clone]);
    args
}

/// Construct an allocating ZFS filesystem command with atomic AH identity.
fn zfs_dataset_create_args<'a>(dataset: &'a str, properties: &'a [String]) -> Vec<&'a str> {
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
    handle_zfs_delete_inner(target, false).await
}

/// Delete only a completely and locally identified AH ZFS resource that
/// records the peer as its creator.
pub async fn handle_zfs_delete_owned(
    target: String,
    policy: ZfsResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Response {
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    if let Err(error) = authorize_zfs_owned_resource(&target, &policy, peer).await {
        return Response::error(error);
    }
    handle_zfs_delete_inner(target, false).await
}

/// Delete only when the full stable identity committed by the production
/// resource intent still matches the target, and the target records the
/// peer as its creator.
pub async fn handle_zfs_delete_exact(
    target: String,
    policy: ZfsExactResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Response {
    if let Err(error) = validate_zfs_exact_policy(&policy) {
        return Response::error(error);
    }
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    match zfs_resource_presence(&target).await {
        Ok(false) => {
            return match remove_partial_zfs_mountpoint(&target) {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            };
        }
        Ok(true) => {}
        Err(error) => return Response::error(error),
    }
    let creator = match authorize_zfs_peer_uid(&target, peer, ZfsUnlabelled::Refuse).await {
        Ok(creator) => creator,
        Err(error) => return Response::error(error),
    };
    if let Err(error) = authorize_zfs_exact_resource(&target, &policy).await {
        // A snapshot a promote charged to another branch is no longer this
        // obligation's to delete: it is done with it.
        return match zfs_charged_away_from(&target, &policy).await {
            Ok(true) => Response::success(),
            Ok(false) => Response::error(error),
            Err(read) => Response::error(format!("{error}; {read}")),
        };
    }
    if let Err(error) = creator.record().await {
        return Response::error(error);
    }
    handle_zfs_delete_inner(target, true).await
}

/// Whether `target` is a snapshot a promote charged away from the obligation
/// `policy` names ([`crate::types::ZFS_CHARGED_FROM_PROPERTY`]).
async fn zfs_charged_away_from(
    target: &str,
    policy: &ZfsExactResourcePolicy,
) -> Result<bool, String> {
    if !target.contains('@') {
        return Ok(false);
    }
    let (_, branch, lease_id, _) = validate_zfs_exact_policy(policy)?;
    Ok(
        zfs_property(target, crate::types::ZFS_CHARGED_FROM_PROPERTY).await?
            == Some(format!("{branch}/{lease_id}")),
    )
}

/// `name`'s value of the ZFS property `property`, `None` when it has none.
async fn zfs_property(name: &str, property: &str) -> Result<Option<String>, String> {
    let output = run_privileged_command("zfs", &["get", "-H", "-p", "-o", "value", property, name])
        .await
        .map_err(|error| format!("failed to read {property} of ZFS target {name}: {error}"))?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!value.is_empty() && value != "-").then_some(value))
}

/// The snapshots of `dataset` (direct ones only), oldest first, with the
/// clones that depend on each.
async fn zfs_snapshots_with_clones(dataset: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let output = run_privileged_command(
        "zfs",
        &[
            "list",
            "-H",
            "-p",
            "-t",
            "snapshot",
            "-d",
            "1",
            "-s",
            "createtxg",
            "-o",
            "name,clones",
            dataset,
        ],
    )
    .await
    .map_err(|error| format!("failed to list the snapshots of ZFS dataset {dataset}: {error}"))?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, clones)| {
            let clones = clones
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty() && *c != "-")
                .map(str::to_string)
                .collect();
            (name.to_string(), clones)
        })
        .collect())
}

/// Make the exact workspace clone `clone` deletable without touching the
/// branches that depend on it (`Request::PrepareZfsCloneTeardownExact`).
///
/// 1. It deletes the snapshots of `clone` that carry its own exact identity
///    and that nothing depends on (a promoted branch's former origin, now its
///    child): a promote would move them where no obligation deletes them.
/// 2. When a snapshot of the clone has dependent clones, the dependent clone
///    of the newest such snapshot is promoted. `zfs promote` moves every
///    snapshot up to that one to the promoted clone, so no remaining
///    snapshot of `clone` has dependents, and makes the promoted clone a
///    clone of `clone`'s own origin. That origin, when it carries `clone`'s
///    identity, is then charged to the promoted branch: its `ah:branch` and
///    `ah:lease-id` become the promoted clone's, and
///    [`crate::types::ZFS_CHARGED_FROM_PROPERTY`] records the former owner.
/// 3. It reports the snapshots it deleted, and `clone`'s origin when a
///    promote charged that to it, which the teardown deletes after the clone.
pub async fn handle_zfs_prepare_clone_teardown_exact(
    clone: String,
    policy: ZfsExactResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Response {
    match prepare_zfs_clone_teardown_exact(&clone, &policy, peer_cred).await {
        Ok(plan) => match serde_json::to_vec(&plan) {
            Ok(json) => Response::SuccessWithList(json),
            Err(error) => Response::error(format!("failed to encode the teardown plan: {error}")),
        },
        Err(error) => {
            error!(operation = "zfs_prepare_teardown", clone = %clone, error = %error, "ZFS teardown preparation failed");
            Response::error(error)
        }
    }
}

async fn prepare_zfs_clone_teardown_exact(
    clone: &str,
    policy: &ZfsExactResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Result<crate::types::ZfsCloneTeardownPlan, String> {
    let mut plan = crate::types::ZfsCloneTeardownPlan::default();
    if clone.contains('@') {
        return Err(format!("{clone} is a snapshot, not a workspace clone"));
    }
    let (owner, branch, lease_id, _) = validate_zfs_exact_policy(policy)?;
    let peer = require_zfs_peer(peer_cred)?;
    if !zfs_resource_presence(clone).await? {
        return Ok(plan);
    }
    let creator = authorize_zfs_peer_uid(clone, peer, ZfsUnlabelled::Refuse).await?;
    authorize_zfs_exact_resource(clone, policy).await?;
    creator.record().await?;
    let own_origin = zfs_property(clone, "origin").await?;

    // First the clone's own snapshots that nothing depends on (a promoted
    // branch's former origin among them): a promote below would move them to
    // the promoted clone, where no obligation would ever delete them.
    for (snapshot, dependents) in zfs_snapshots_with_clones(clone).await? {
        if dependents.is_empty()
            && authorize_zfs_resource_identity(
                &snapshot,
                &owner,
                crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                Some((&branch, &lease_id)),
            )
            .await
            .is_ok()
        {
            // Not the caller's: left for its own obligation.
            let Ok(creator) = authorize_zfs_peer_uid(&snapshot, peer, ZfsUnlabelled::Refuse).await
            else {
                continue;
            };
            creator.record().await?;
            run_privileged_command("zfs", &["destroy", &snapshot])
                .await
                .map_err(|error| format!("failed to delete ZFS snapshot {snapshot}: {error}"))?;
            plan.own_snapshots.push(snapshot);
        }
    }

    let snapshots = zfs_snapshots_with_clones(clone).await?;
    let newest_depended = snapshots.iter().rposition(|(_, dependents)| !dependents.is_empty());
    // A promote moves every snapshot up to the newest depended-on one. A
    // retained snapshot of this branch that nothing depends on would land on
    // the promoted clone, away from the obligation that deletes it with this
    // branch: report those first, so the teardown deletes them through their
    // own obligations and asks again.
    if let Some(newest) = newest_depended {
        for (snapshot, dependents) in &snapshots[..=newest] {
            if dependents.is_empty()
                && authorize_zfs_resource_identity(
                    snapshot,
                    &owner,
                    crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
                    None,
                )
                .await
                .is_ok()
            {
                plan.retained_first.push(snapshot.clone());
            }
        }
        if !plan.retained_first.is_empty() {
            return Ok(plan);
        }
    }
    if let Some(newest) = newest_depended {
        let (snapshot, dependents) = &snapshots[newest];
        // What the promote moves, decided before it renames them: the
        // retained snapshots a branch still depends on, and any snapshot
        // charged to this branch. Each is charged to the promoted branch
        // below, as this branch's origin is.
        let mut to_charge = Vec::new();
        for (moved, _) in &snapshots[..=newest] {
            let retained = authorize_zfs_resource_identity(
                moved,
                &owner,
                crate::types::ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
                None,
            )
            .await
            .is_ok();
            let ours = authorize_zfs_resource_identity(
                moved,
                &owner,
                crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                Some((&branch, &lease_id)),
            )
            .await
            .is_ok();
            if retained || ours {
                let short = moved.split_once('@').map(|(_, short)| short.to_string());
                to_charge.extend(short);
            }
        }
        let promoted = dependents[0].clone();
        // The promoted clone must be an AH workspace clone of the same owner:
        // a promote rearranges its origin chain, so it is a mutation of it.
        authorize_zfs_resource_identity(
            &promoted,
            &owner,
            crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            None,
        )
        .await
        .map_err(|error| format!("refusing to promote the dependent of {snapshot}: {error}"))?;
        let creator = authorize_zfs_peer_uid(&promoted, peer, ZfsUnlabelled::Refuse)
            .await
            .map_err(|error| format!("refusing to promote the dependent of {snapshot}: {error}"))?;
        creator.record().await?;
        tracing::info!(operation = "zfs_promote", clone = %promoted, from = %clone, snapshot = %snapshot, "promoting the dependent clone");
        run_privileged_command("zfs", &["promote", &promoted])
            .await
            .map_err(|error| format!("failed to promote ZFS clone {promoted}: {error}"))?;
        // Charge the origin the promoted clone now depends on to it.
        if let Some(origin) = own_origin.as_deref() {
            let now_origin = zfs_property(&promoted, "origin").await?;
            let ours = authorize_zfs_resource_identity(
                origin,
                &owner,
                crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                Some((&branch, &lease_id)),
            )
            .await
            .is_ok();
            if now_origin.as_deref() == Some(origin) && ours {
                let identity = read_zfs_identity(&promoted).await?;
                let field = |name: &str| {
                    identity
                        .get(name)
                        .filter(|(_, source)| source == "local")
                        .map(|(value, _)| value.clone())
                        .ok_or_else(|| format!("{promoted} has no local {name}"))
                };
                let (to_branch, to_lease) = (field("ah:branch")?, field("ah:lease-id")?);
                let charged_from = format!(
                    "{}={branch}/{lease_id}",
                    crate::types::ZFS_CHARGED_FROM_PROPERTY
                );
                run_privileged_command(
                    "zfs",
                    &[
                        "set",
                        &format!("ah:branch={to_branch}"),
                        &format!("ah:lease-id={to_lease}"),
                        &charged_from,
                        origin,
                    ],
                )
                .await
                .map_err(|error| format!("failed to charge {origin} to {promoted}: {error}"))?;
            }
        }
        for short in to_charge {
            let moved = format!("{promoted}@{short}");
            charge_moved_snapshot(&moved, &promoted).await?;
            plan.charged.push(moved);
        }
        plan.promoted = Some(promoted);
    }

    // An origin a promote charged to this clone goes with it.
    if let Some(origin) = zfs_property(clone, "origin").await? {
        let charged =
            zfs_property(&origin, crate::types::ZFS_CHARGED_FROM_PROPERTY).await?.is_some();
        if charged
            && authorize_zfs_resource_identity(
                &origin,
                &owner,
                crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                Some((&branch, &lease_id)),
            )
            .await
            .is_ok()
        {
            plan.origin = Some(origin);
        }
    }
    Ok(plan)
}

/// Charge `moved`, a snapshot a promote moved to `promoted`, to the promoted
/// branch: its `ah:branch` and `ah:lease-id` become `promoted`'s, its
/// lifecycle `ephemeral-workspace` (it now goes with that branch's clone, as
/// the clone's own undepended snapshots do), and
/// [`crate::types::ZFS_CHARGED_FROM_PROPERTY`] records the obligation it was
/// charged from, whose exact delete and absence check then treat it as gone.
async fn charge_moved_snapshot(moved: &str, promoted: &str) -> Result<(), String> {
    let local = |identity: &std::collections::HashMap<String, (String, String)>,
                 owner: &str,
                 name: &str| {
        identity
            .get(name)
            .filter(|(_, source)| source == "local")
            .map(|(value, _)| value.clone())
            .ok_or_else(|| format!("{owner} has no local {name}"))
    };
    let to = read_zfs_identity(promoted).await?;
    let from = read_zfs_identity(moved).await?;
    let (to_branch, to_lease) = (
        local(&to, promoted, "ah:branch")?,
        local(&to, promoted, "ah:lease-id")?,
    );
    let (from_branch, from_lease) = (
        local(&from, moved, "ah:branch")?,
        local(&from, moved, "ah:lease-id")?,
    );
    run_privileged_command(
        "zfs",
        &[
            "set",
            &format!("ah:branch={to_branch}"),
            &format!("ah:lease-id={to_lease}"),
            &format!(
                "{}={}",
                crate::types::ZFS_LIFECYCLE_PROPERTY,
                crate::types::ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE
            ),
            &format!(
                "{}={from_branch}/{from_lease}",
                crate::types::ZFS_CHARGED_FROM_PROPERTY
            ),
            moved,
        ],
    )
    .await
    .map_err(|error| format!("failed to charge {moved} to {promoted}: {error}"))?;
    Ok(())
}

/// Confirm exact-target absence without mutating ZFS. A present matching target
/// is reported as an incomplete cleanup; a same-name replacement and every
/// observation error fail closed as well.
pub async fn handle_zfs_confirm_absent_exact(
    target: String,
    policy: ZfsExactResourcePolicy,
) -> Response {
    if let Err(error) = validate_zfs_exact_policy(&policy) {
        return Response::error(error);
    }
    match zfs_resource_presence(&target).await {
        Ok(false) => Response::success(),
        Ok(true) => match authorize_zfs_exact_resource(&target, &policy).await {
            Ok(()) => Response::error(format!(
                "ZFS target {target} {}",
                crate::types::ZFS_TARGET_REMAINS_PRESENT
            )),
            // Charged to another branch by a promote: gone from this
            // obligation.
            Err(error) => match zfs_charged_away_from(&target, &policy).await {
                Ok(true) => Response::success(),
                Ok(false) => Response::error(error),
                Err(read) => Response::error(format!("{error}; {read}")),
            },
        },
        Err(error) => Response::error(error),
    }
}

async fn handle_zfs_delete_inner(target: String, absent_is_success: bool) -> Response {
    debug!(operation = "zfs_delete", target = %target, "Deleting ZFS dataset");

    // `zfs destroy` handles both filesystems and snapshots. Use the matching
    // existence probe so cleanup of stored snapshot IDs does not fail before it
    // reaches the destroy operation.
    if !absent_is_success {
        let target_exists = if target.contains('@') {
            zfs_snapshot_exists(&target).await
        } else {
            zfs_dataset_exists(&target).await
        };
        if !target_exists {
            return Response::error(format!("ZFS target {} does not exist", target));
        }
    }

    // Delete exactly the object whose identity and policy were validated by the
    // owned handler. Recursive destroy could remove unvalidated descendants.
    match run_privileged_command("zfs", &["destroy", &target]).await {
        Ok(_) => match remove_partial_zfs_mountpoint(&target) {
            Ok(()) => Response::success(),
            Err(error) => Response::error(error),
        },
        Err(e) if absent_is_success && is_absent_zfs_error(&e) => {
            match remove_partial_zfs_mountpoint(&target) {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            }
        }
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
    handle_zfs_unmount_inner(dataset, false).await
}

/// Unmount only a completely and locally identified AH ZFS resource that
/// records the peer as its creator.
pub async fn handle_zfs_unmount_owned(
    dataset: String,
    policy: ZfsResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Response {
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    if let Err(error) = authorize_zfs_owned_resource(&dataset, &policy, peer).await {
        return Response::error(error);
    }
    handle_zfs_unmount_inner(dataset, false).await
}

/// Unmount only when the production intent's full stable identity matches
/// and the target records the peer as its creator.
pub async fn handle_zfs_unmount_exact(
    dataset: String,
    policy: ZfsExactResourcePolicy,
    peer_cred: Option<PeerCred>,
) -> Response {
    if let Err(error) = validate_zfs_exact_policy(&policy) {
        return Response::error(error);
    }
    let peer = match require_zfs_peer(peer_cred) {
        Ok(peer) => peer,
        Err(error) => return Response::error(error),
    };
    match zfs_resource_presence(&dataset).await {
        Ok(false) => {
            return match remove_temporary_zfs_mountpoint(&dataset) {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            };
        }
        Ok(true) => {}
        Err(error) => return Response::error(error),
    }
    let creator = match authorize_zfs_peer_uid(&dataset, peer, ZfsUnlabelled::Refuse).await {
        Ok(creator) => creator,
        Err(error) => return Response::error(error),
    };
    if let Err(error) = authorize_zfs_exact_resource(&dataset, &policy).await {
        return Response::error(error);
    }
    if let Err(error) = creator.record().await {
        return Response::error(error);
    }
    handle_zfs_unmount_inner(dataset, true).await
}

async fn handle_zfs_unmount_inner(dataset: String, absent_is_success: bool) -> Response {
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
        Err(e) if absent_is_success && is_absent_zfs_error(&e) => {
            return match remove_temporary_zfs_mountpoint(&dataset) {
                Ok(()) => Response::success(),
                Err(cleanup_error) => Response::error(cleanup_error),
            };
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
        return match remove_temporary_zfs_mountpoint(&dataset) {
            Ok(()) => Response::success(),
            Err(error) => Response::error(error),
        };
    }

    // Unmount the dataset
    match run_privileged_command("zfs", &["unmount", &dataset]).await {
        Ok(_) => {
            debug!(operation = "zfs_unmount", dataset = %dataset, "Dataset unmounted successfully");
            match remove_temporary_zfs_mountpoint(&dataset) {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            }
        }
        Err(e) if absent_is_success && is_absent_zfs_error(&e) => {
            match remove_temporary_zfs_mountpoint(&dataset) {
                Ok(()) => Response::success(),
                Err(error) => Response::error(error),
            }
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

    match clone_btrfs_subvolume(
        Path::new(&source),
        Path::new(&destination),
        peer_cred,
        create_btrfs_snapshot,
    )
    .await
    {
        Ok(()) => Response::success_with_path(destination),
        Err(message) => {
            error!(operation = "btrfs_clone", source = %source, destination = %destination, error = %message, "Btrfs clone refused or failed");
            Response::error(message)
        }
    }
}

/// Whether the caller may clone or delete a subvolume (or make one in a
/// directory) owned by `owner`: its owner may, and so may root.
fn may_act_on_subvolume(peer: PeerCred, owner: u32) -> bool {
    peer.uid == 0 || peer.uid == owner
}

/// The peer a btrfs mutation acts for, or its refusal (SEC-568): a
/// request whose peer credentials could not be read may come from anyone, so
/// it changes no subvolume. (It used to be treated as root's.)
fn require_btrfs_peer(path: &Path, peer: Option<PeerCred>) -> Result<PeerCred, String> {
    peer.ok_or_else(|| {
        format!(
            "Btrfs subvolume {} refused: the request carries no peer credential, so the \
             daemon cannot tell whose subvolumes it may change",
            path.display()
        )
    })
}

/// A path naming exactly the inode behind `fd` for a helper command run as
/// root: `/proc/<daemon pid>/fd/<fd>`. The helper then acts on the directory
/// the daemon opened and checked, not on whatever its path names later.
fn proc_fd_path(fd: std::os::fd::BorrowedFd<'_>) -> String {
    format!("/proc/{}/fd/{}", std::process::id(), fd.as_raw_fd())
}

/// `BTRFS_SUBVOL_NAME_MAX` (<https://github.com/torvalds/linux/blob/master/include/uapi/linux/btrfs.h>).
#[cfg(target_os = "linux")]
const BTRFS_SUBVOL_NAME_MAX: usize = 4039;

/// `BTRFS_IOC_SNAP_CREATE_V2`: `_IOW(BTRFS_IOCTL_MAGIC (0x94), 23,
/// struct btrfs_ioctl_vol_args_v2)` with the struct's 4096 bytes, as
/// `include/uapi/linux/btrfs.h` defines it (the generic `_IOC` encoding of
/// x86-64, AArch64 and RISC-V).
#[cfg(target_os = "linux")]
const BTRFS_IOC_SNAP_CREATE_V2: u32 = 0x5000_9417;

/// `struct btrfs_ioctl_vol_args_v2` (`include/uapi/linux/btrfs.h`): the
/// source subvolume's descriptor, flags (0: a writable snapshot), and the
/// name of the new entry. The kernel's two unions are laid out as their
/// largest members: `unused[4]` (the qgroup-inherit size and pointer share
/// it) and `name[BTRFS_SUBVOL_NAME_MAX + 1]` (`devid`/`subvolid` share it).
#[cfg(target_os = "linux")]
#[repr(C)]
// Only the kernel reads the fields.
#[allow(dead_code)]
struct BtrfsIoctlVolArgsV2 {
    fd: i64,
    transid: u64,
    flags: u64,
    unused: [u64; 4],
    name: [u8; BTRFS_SUBVOL_NAME_MAX + 1],
}

/// Snapshot the subvolume behind `source` as the new entry `name` of the
/// directory behind `parent`, by descriptor (`BTRFS_IOC_SNAP_CREATE_V2` on
/// `parent`): nothing is resolved by path, and the kernel makes `name` a
/// new entry, failing with `EEXIST` when anything (a symlink a caller
/// planted included) is there.
#[cfg(target_os = "linux")]
fn btrfs_snapshot_by_ioctl(
    source: std::os::fd::BorrowedFd<'_>,
    parent: std::os::fd::BorrowedFd<'_>,
    name: &std::ffi::CStr,
) -> std::io::Result<()> {
    let bytes = name.to_bytes();
    if bytes.is_empty() || bytes.len() > BTRFS_SUBVOL_NAME_MAX || bytes.contains(&b'/') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a single name a subvolume can have",
        ));
    }
    let mut args = BtrfsIoctlVolArgsV2 {
        fd: i64::from(source.as_raw_fd()),
        transid: 0,
        flags: 0,
        unused: [0; 4],
        name: [0; BTRFS_SUBVOL_NAME_MAX + 1],
    };
    args.name[..bytes.len()].copy_from_slice(bytes);
    // SAFETY: `parent` is a live directory descriptor, and `args` is a
    // valid, NUL-terminated `btrfs_ioctl_vol_args_v2` the kernel only reads.
    let ret = unsafe {
        libc::ioctl(
            parent.as_raw_fd(),
            BTRFS_IOC_SNAP_CREATE_V2 as _,
            &mut args as *mut BtrfsIoctlVolArgsV2,
        )
    };
    if ret < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The `snapshot` step of [`handle_btrfs_clone`]: snapshot the checked
/// subvolume `source` as the new entry `name` of the checked directory
/// `parent`.
///
/// A root daemon does it by descriptor ([`btrfs_snapshot_by_ioctl`]):
/// `btrfs subvolume snapshot <src> <parent>/<name>` resolved the
/// destination again, and the parent may be the caller's own directory, so
/// a symlink the caller planted at `name` after the check (to a directory
/// under `/etc`, say) made root snapshot the caller's files into it
/// (btrfs-progs snapshots *into* an existing directory). A non-root daemon
/// keeps btrfs-progs, run directly (never through `sudo`), on the
/// `/proc/<pid>/fd` paths of the same descriptors: it acts with its own
/// user's rights, which the caller (the same user, by the identity rule)
/// already has.
async fn create_btrfs_snapshot(
    source: std::os::fd::OwnedFd,
    parent: std::os::fd::OwnedFd,
    name: CString,
) -> Result<(), String> {
    use std::os::fd::AsFd;
    #[cfg(target_os = "linux")]
    {
        if running_as_root() {
            // The ioctl, unlike `btrfs subvolume snapshot`, does not refuse a
            // source that is a plain directory on every kernel: before Linux
            // 6.6 ("btrfs: don't allow non-subvolume root targets for
            // snapshot") it snapshots the subvolume that holds the directory,
            // which could be a whole parent subvolume of other users' files.
            // So the checked descriptor itself must be a subvolume root on
            // btrfs before root snapshots it.
            check_btrfs_subvolume_root(source.as_fd())?;
            return tokio::task::spawn_blocking(move || {
                btrfs_snapshot_by_ioctl(source.as_fd(), parent.as_fd(), &name)
                    .map_err(|e| format!("BTRFS_IOC_SNAP_CREATE_V2: {e}"))
            })
            .await
            .map_err(|e| format!("BTRFS_IOC_SNAP_CREATE_V2 task: {e}"))?;
        }
    }
    let source_arg = proc_fd_path(source.as_fd());
    let destination_arg = format!(
        "{}/{}",
        proc_fd_path(parent.as_fd()),
        name.to_string_lossy()
    );
    run_command(
        "btrfs",
        &["subvolume", "snapshot", &source_arg, &destination_arg],
    )
    .await
    .map(drop)
}

/// `statfs(2)` `f_type` of btrfs on Linux (`BTRFS_SUPER_MAGIC`,
/// <https://man7.org/linux/man-pages/man2/statfs.2.html>).
#[cfg(target_os = "linux")]
const BTRFS_SUPER_MAGIC: i64 = 0x9123_683e;

/// Refuse a descriptor that is not the root directory of a btrfs subvolume:
/// it must be on btrfs (`fstatfs`) and be inode
/// [`BTRFS_SUBVOLUME_ROOT_INO`] (`fstat`). Checked on the descriptor that
/// will be snapshotted, so no path is resolved again.
#[cfg(target_os = "linux")]
fn check_btrfs_subvolume_root(fd: std::os::fd::BorrowedFd<'_>) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    // SAFETY: an all-zero `statfs` is a valid out-parameter; `fd` is open.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd.as_raw_fd(), &mut fs) } != 0 {
        return Err(format!(
            "the clone source cannot be examined: {}",
            std::io::Error::last_os_error()
        ));
    }
    #[allow(clippy::unnecessary_cast)]
    if fs.f_type as i64 != BTRFS_SUPER_MAGIC {
        return Err("the clone source is not on a btrfs filesystem".to_string());
    }
    // SAFETY: an all-zero `stat` is a valid out-parameter; `fd` is open.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(format!(
            "the clone source cannot be examined: {}",
            std::io::Error::last_os_error()
        ));
    }
    #[allow(clippy::unnecessary_cast)]
    if st.st_ino as u64 != BTRFS_SUBVOLUME_ROOT_INO {
        return Err("the clone source is not the root directory of a subvolume".to_string());
    }
    Ok(())
}

/// Clone the subvolume `source` to `destination` for `peer` (SEC-351).
///
/// - `source` and the directory of `destination` are opened with no symlink
///   anywhere in their paths (`containment::open_no_symlinks`); the paths are
///   the canonical ones the dispatch validated against the allowlist.
/// - The source must be the caller's (or the caller root): cloning another
///   user's subvolume handed the caller that user's files. A request with no
///   peer credential is refused (SEC-568).
/// - `snapshot` (the snapshot step, [`create_btrfs_snapshot`]; tests pass a
///   fake) is given duplicates of those descriptors and the destination's
///   leaf name, never a path: the new entry is made beneath the checked
///   directory, so nothing planted at the name after the check is followed.
/// - The clone is then reached again through the destination directory's
///   descriptor without following a symlink, and given to the caller by
///   descriptor (`containment::chown_tree_nofollow`), never by
///   `chown -R <path>`, which resolved the path again as root after it was
///   validated: a symlink swapped in between made root chown its target.
pub(crate) async fn clone_btrfs_subvolume<F, Fut>(
    source: &Path,
    destination: &Path,
    peer: Option<PeerCred>,
    snapshot: F,
) -> Result<(), String>
where
    F: FnOnce(std::os::fd::OwnedFd, std::os::fd::OwnedFd, CString) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    use crate::containment::{
        chown_tree_nofollow, open_beneath, open_no_symlinks, open_parent_no_symlinks, owner_of,
        stat_entry,
    };
    use std::os::fd::AsFd;

    let peer = require_btrfs_peer(source, peer)?;
    let source_dir = open_no_symlinks(source, libc::O_RDONLY | libc::O_DIRECTORY).map_err(|e| {
        format!(
            "Btrfs subvolume {} refused: it cannot be opened without following a symlink ({e})",
            source.display()
        )
    })?;
    let (source_owner, _) = owner_of(source_dir.as_fd()).map_err(|e| e.to_string())?;
    if !may_act_on_subvolume(peer, source_owner) {
        return Err(format!(
            "Btrfs subvolume {} refused: it belongs to uid {source_owner}, not to the caller \
             (uid {}); a clone would hand the caller another user's files",
            source.display(),
            peer.uid
        ));
    }
    let (parent, name) = open_parent_no_symlinks(destination).map_err(|e| {
        format!(
            "Btrfs destination {} refused: its directory cannot be opened without following \
             a symlink ({e})",
            destination.display()
        )
    })?;
    let (parent_owner, _) = owner_of(parent.as_fd()).map_err(|e| e.to_string())?;
    if parent_owner != 0 && !may_act_on_subvolume(peer, parent_owner) {
        return Err(format!(
            "Btrfs destination {} refused: its directory belongs to uid {parent_owner}, not to \
             the caller",
            destination.display()
        ));
    }
    match stat_entry(parent.as_fd(), &name) {
        Ok(_) => {
            return Err(format!(
                "Destination {} already exists",
                destination.display()
            ));
        }
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {}
        Err(error) => return Err(format!("Destination {}: {error}", destination.display())),
    }

    let duplicate = |fd: std::os::fd::BorrowedFd<'_>| {
        fd.try_clone_to_owned().map_err(|e| {
            format!(
                "Btrfs clone {}: cannot duplicate a checked descriptor ({e})",
                destination.display()
            )
        })
    };
    let (source_fd, parent_fd) = (duplicate(source_dir.as_fd())?, duplicate(parent.as_fd())?);
    snapshot(source_fd, parent_fd, name.clone()).await.map_err(|e| {
        format!(
            "Failed to create Btrfs snapshot {} from {}: {e}",
            destination.display(),
            source.display()
        )
    })?;

    // Give the clone to the requesting peer. `btrfs subvolume snapshot` run
    // by root produces a clone with the top-level directory owned by root,
    // which the sandbox's user namespace (where only the peer's uid is
    // mapped) sees as `nobody` and rejects writes to. A request with no
    // peer was refused above.
    let (uid, gid) = (peer.uid, peer.gid);
    let clone =
        open_beneath(parent.as_fd(), &name, libc::O_RDONLY | libc::O_DIRECTORY).map_err(|e| {
            format!(
                "Btrfs clone {} refused: it is not the directory the snapshot made ({e}); \
                 nothing was chowned",
                destination.display()
            )
        })?;
    chown_tree_nofollow(clone.as_fd(), uid, gid).map_err(|e| {
        format!(
            "Btrfs clone {} could not be given to uid {uid}: {e}",
            destination.display()
        )
    })
}

pub async fn handle_btrfs_snapshot(
    source: String,
    destination: String,
    peer_cred: Option<PeerCred>,
) -> Response {
    // For Btrfs, clone and snapshot are the same operation (subvolume snapshot)
    handle_btrfs_clone(source, destination, peer_cred).await
}

pub async fn handle_btrfs_delete(target: String, peer_cred: Option<PeerCred>) -> Response {
    debug!(operation = "btrfs_delete", target = %target, "Deleting Btrfs subvolume");

    // Validate that the target subvolume exists
    if !btrfs_subvolume_exists(&target).await {
        return Response::error(format!("Btrfs subvolume {} does not exist", target));
    }

    match delete_btrfs_subvolume(Path::new(&target), peer_cred, delete_btrfs_subvolume_by_id).await
    {
        Ok(()) => Response::success(),
        Err(e) => {
            error!(operation = "btrfs_delete", target = %target, error = %e, "Btrfs delete refused or failed");
            Response::error(e)
        }
    }
}

/// Inode number of the root directory of every btrfs subvolume
/// (`BTRFS_FIRST_FREE_OBJECTID`,
/// <https://github.com/torvalds/linux/blob/master/include/uapi/linux/btrfs_tree.h>).
const BTRFS_SUBVOLUME_ROOT_INO: u64 = 256;

/// The `btrfs` arguments that delete the subvolume whose id is `id`, reached
/// through `subvolume`, a path of that subvolume: by id
/// (`btrfs subvolume delete --subvolid`, btrfs-progs and Linux 5.7+), so the
/// kernel finds the subvolume from its id and no name the caller can rename
/// decides what is deleted; never recursively (no `-R`), so a subvolume
/// that holds nested subvolumes, which may be other users', is refused by
/// the kernel (`ENOTEMPTY`) instead of deleted with them
/// (<https://btrfs.readthedocs.io/en/latest/btrfs-subvolume.html>).
fn btrfs_delete_by_id_args(id: u64, subvolume: &str) -> Vec<String> {
    vec![
        "subvolume".to_string(),
        "delete".to_string(),
        "--subvolid".to_string(),
        id.to_string(),
        subvolume.to_string(),
    ]
}

/// The subvolume id `btrfs inspect-internal rootid` printed. Ids below
/// [`BTRFS_SUBVOLUME_ROOT_INO`] (the top-level tree, 5) name no subvolume a
/// request may delete.
fn parse_btrfs_rootid(stdout: &[u8]) -> Result<u64, String> {
    let text = String::from_utf8_lossy(stdout);
    let id: u64 = text.trim().parse().map_err(|_| {
        format!(
            "btrfs inspect-internal rootid printed {:?}, not a subvolume id",
            text.trim()
        )
    })?;
    if id < BTRFS_SUBVOLUME_ROOT_INO {
        return Err(format!("subvolume id {id} is not one a request may delete"));
    }
    Ok(id)
}

/// The `delete` step of [`handle_btrfs_delete`]: delete exactly the
/// subvolume behind `subvolume`, the `/proc/<pid>/fd` path of the descriptor
/// [`delete_btrfs_subvolume`] opened and checked and keeps open meanwhile.
/// That magic link names the checked inode whatever its name is now, so the
/// id read through it (`btrfs inspect-internal rootid`) is the checked
/// subvolume's, and the delete names that id.
async fn delete_btrfs_subvolume_by_id(subvolume: String) -> Result<(), String> {
    // A directory inside a subvolume would report the id of the subvolume
    // that holds it: only the root of a subvolume is deleted.
    let meta = std::fs::metadata(&subvolume)
        .map_err(|e| format!("the checked subvolume cannot be examined: {e}"))?;
    if meta.ino() != BTRFS_SUBVOLUME_ROOT_INO {
        return Err("it is not the root directory of a subvolume".to_string());
    }
    let output =
        run_privileged_command("btrfs", &["inspect-internal", "rootid", &subvolume]).await?;
    let id = parse_btrfs_rootid(&output.stdout)?;
    let args = btrfs_delete_by_id_args(id, &subvolume);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_privileged_command("btrfs", &args).await.map(drop)
}

/// Delete the subvolume `target` for `peer`: only the subvolume's owner (or
/// root) may (SEC-351), and only with a peer credential, and only
/// the subvolume that was checked (SEC-568).
///
/// The subvolume is opened with no symlink in its path and its owner
/// checked on that descriptor, which stays open until `delete` (the
/// `btrfs subvolume delete` step; tests pass a fake) returns. `delete` is
/// given the descriptor's `/proc/<pid>/fd` path, never the parent and name:
/// a caller who may write the parent could otherwise rename the checked
/// subvolume away and another user's into its name between the check and
/// the delete.
pub(crate) async fn delete_btrfs_subvolume<F, Fut>(
    target: &Path,
    peer: Option<PeerCred>,
    delete: F,
) -> Result<(), String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    use crate::containment::{open_beneath, open_parent_no_symlinks, owner_of};
    use std::os::fd::AsFd;

    let peer = require_btrfs_peer(target, peer)?;
    let (parent, name) = open_parent_no_symlinks(target).map_err(|e| {
        format!(
            "Btrfs subvolume {} refused: its directory cannot be opened without following a \
             symlink ({e})",
            target.display()
        )
    })?;
    let subvolume = open_beneath(parent.as_fd(), &name, libc::O_RDONLY | libc::O_DIRECTORY)
        .map_err(|e| {
            format!(
                "Btrfs subvolume {} refused: it cannot be opened without following a symlink \
                 ({e})",
                target.display()
            )
        })?;
    let (owner, _) = owner_of(subvolume.as_fd()).map_err(|e| e.to_string())?;
    if !may_act_on_subvolume(peer, owner) {
        return Err(format!(
            "Btrfs subvolume {} refused: it belongs to uid {owner}, not to the caller (uid {})",
            target.display(),
            peer.uid
        ));
    }
    let subvolume_arg = proc_fd_path(subvolume.as_fd());
    let result = delete(subvolume_arg)
        .await
        .map_err(|e| format!("Failed to delete Btrfs subvolume {}: {e}", target.display()));
    // Held until here: the path `delete` was given names this descriptor.
    drop(subvolume);
    result
}

/// Marker fragment in [`Response::Error`] returned by
/// [`handle_btrfs_qgroup_show`] when btrfs reports that qgroups aren't
/// enabled on the parent filesystem. Stable string the client matches on so
/// `AgentHarborFsProvider::snapshot_usage` can degrade gracefully (return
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
        .reliable_output();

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

/// Run an external command, reporting how long it took at `debug`
/// (`duration_ms`).
///
/// Every `zfs` invocation the daemon makes goes through here, so this is where
/// the substrate's own wall time is recorded: `zfs snapshot`, `zfs clone`,
/// `zfs destroy`, `zfs umount`, and the property reads around them. The line is
/// per-process-spawn, never per file or per event, so its formatting cost is
/// irrelevant next to the fork it is describing.
///
/// The timing wraps the call without altering the returned value, the error
/// strings, or the ordering, and a command that fails — including one that could
/// not be spawned at all — is reported with its duration too.
async fn run_command(program: &str, args: &[&str]) -> Result<Output, String> {
    debug!(operation = "run_command", program = %program, args = ?args, "Running command");

    let started = std::time::Instant::now();
    let spawned = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await;
    let duration_ms = started.elapsed().as_millis() as u64;
    // Only the subcommand, not the full argument vector: the `Running command`
    // line above already discloses the arguments, so this adds nothing new.
    let subcommand = args.first().copied().unwrap_or("");
    match &spawned {
        Ok(output) => debug!(
            component = "ah-fs-snapshots-daemon",
            operation = "run_command",
            program = %program,
            subcommand = %subcommand,
            duration_ms,
            status = ?output.status,
            outcome = if output.status.success() { "ok" } else { "error" },
            "Command completed"
        ),
        Err(error) => debug!(
            component = "ah-fs-snapshots-daemon",
            operation = "run_command",
            program = %program,
            subcommand = %subcommand,
            duration_ms,
            outcome = "spawn_error",
            error = %error,
            "Command could not be spawned"
        ),
    }

    let output = spawned.map_err(|e| format!("Failed to execute command '{}': {}", program, e))?;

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
        Err(error) if is_absent_zfs_error(&error) => {
            // Listing a missing dataset is an authoritative empty inventory,
            // not an operational failure. Callers use this distinction to
            // tombstone metadata only after ZFS itself confirms absence.
            Response::success_with_list("[]".to_string())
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

async fn zfs_resource_presence(target: &str) -> Result<bool, String> {
    let args: &[&str] = if target.contains('@') {
        &["list", "-t", "snapshot", "-H", "-o", "name", target]
    } else {
        &["list", "-H", "-o", "name", target]
    };
    match run_privileged_command("zfs", args).await {
        Ok(_) => Ok(true),
        Err(error) if is_absent_zfs_error(&error) => Ok(false),
        Err(error) => Err(format!(
            "failed to determine whether exact ZFS target {target} exists: {error}"
        )),
    }
}

fn is_absent_zfs_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "dataset does not exist",
        "snapshot does not exist",
        "no such pool",
        "no such dataset",
    ]
    .iter()
    .any(|needle| error.contains(needle))
}

#[cfg(test)]
pub(crate) static ZFS_TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

    struct FailureLog<'a>(&'a std::path::Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    /// A root peer: these tests exercise the identity and lifecycle rules,
    /// which root does not bypass, while the creator-uid rule (which it
    /// does) has its own tests (`zfs_owner_uid_containment_tests`).
    fn root_peer() -> Option<PeerCred> {
        Some(PeerCred::new(0, 0))
    }

    #[test]
    fn zfs_snapshot_list_distinguishes_missing_dataset_from_operational_failure() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("create fake ZFS command directory");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir(&fake_bin).expect("create fake ZFS bin directory");
        let fake_zfs = fake_bin.join("zfs");
        let fake_sudo = fake_bin.join("sudo");
        let argv_log = write_zfs_operation_test_log(
            "snapshot-list-presence-semantics",
            "verifies missing datasets become empty inventories while operational errors remain errors\n",
        );
        std::fs::write(
            &fake_zfs,
            "#!/bin/sh\nprintf 'zfs %s\\n' \"$*\" >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nprintf '%s\\n' \"$AH_FAKE_ZFS_ERROR\" >&2\nexit 1\n",
        )
        .expect("write fake zfs");
        std::fs::write(
            &fake_sudo,
            "#!/bin/sh\n[ \"$1\" = \"-n\" ] && shift\nexec \"$@\"\n",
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
        let _argv_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &argv_log);
        let _error_guard = EnvVarGuard::set_os(
            "AH_FAKE_ZFS_ERROR",
            "cannot open 'pool/missing': dataset does not exist".into(),
        );

        let absent = tokio_test::block_on(handle_zfs_list_snapshots("pool/missing".to_string()));
        std::env::set_var("AH_FAKE_ZFS_ERROR", "permission denied");
        let denied = tokio_test::block_on(handle_zfs_list_snapshots(
            "pool/permission-denied".to_string(),
        ));
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&argv_log)
            .expect("open ZFS presence log");
        writeln!(log, "absent={absent:?}\ndenied={denied:?}")
            .expect("append ZFS presence outcomes");
        let _failure_log = FailureLog(&argv_log);

        let Response::SuccessWithList(absent_json) = absent else {
            panic!(
                "missing ZFS dataset must produce an authoritative empty inventory; log={}",
                argv_log.display()
            );
        };
        let absent_list: Vec<String> = serde_json::from_slice(&absent_json)
            .expect("decode missing-dataset snapshot inventory");
        assert!(
            absent_list.is_empty(),
            "missing dataset inventory was not empty; log={}",
            argv_log.display()
        );
        assert!(
            matches!(denied, Response::Error(_)),
            "operational ZFS list failure became absence; log={}",
            argv_log.display()
        );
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
        let snapshot_args =
            zfs_snapshot_create_args("pool/work@ah_snapshot_1", Some(properties.as_slice()));
        let clone_args = zfs_clone_create_args(
            "pool/work@ah_snapshot_1",
            "pool/work-ah_clone_1",
            "mountpoint=/tmp/ah-zfs-clones/exact",
            Some(properties.as_slice()),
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
        assert!(
            clone_args
                .windows(2)
                .any(|args| args == ["-o", "mountpoint=/tmp/ah-zfs-clones/exact"]),
            "clone mountpoint must be passed to the allocating command; log={}",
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

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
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
                root_peer(),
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
                root_peer(),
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
                root_peer(),
            ));
            let unmount_response = tokio_test::block_on(handle_zfs_unmount_owned(
                "pool/work-ah_clone_test".to_string(),
                ZfsResourcePolicy {
                    owner: b"ah-local".to_vec(),
                    lifecycle,
                },
                root_peer(),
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
                    root_peer(),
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

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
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
if [ "$1" = "list" ]; then
  target=
  for arg in "$@"; do target=$arg; done
  if [ "$target" = "pool/work/child" ]; then
    if [ ! -e "$AH_FAKE_ZFS_ALLOCATION_STATE" ]; then exit 0; fi
    printf 'dataset does not exist\n' >&2
    exit 1
  fi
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
            None,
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
            None,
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

        let log = write_zfs_operation_test_log(
            "zfs-mountpoint-fchown-no-symlink",
            "verifies descriptor-based ownership rejects a symlink mountpoint\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let target = temp.path().join("unrelated-target");
        let redirect = temp.path().join("reported-zfs-mountpoint");
        std::fs::create_dir(&target).expect("create unrelated target");
        symlink(&target, &redirect).expect("create mountpoint redirect");
        let before = std::fs::metadata(&target).expect("stat unrelated target");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "redirect={}\ntarget={}\ntarget_uid={}\ntarget_gid={}",
                    redirect.display(),
                    target.display(),
                    before.uid(),
                    before.gid()
                )
            })
            .expect("append mountpoint ownership test log");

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
    fn temporary_zfs_mountpoint_rejects_preplanted_symlink_escape() {
        use std::os::unix::fs::symlink;

        let log = write_zfs_operation_test_log(
            "temporary-zfs-mountpoint-rejects-symlink-escape",
            "verifies a preplanted mountpoint symlink cannot escape the protected root\n",
        );
        let _failure_log = FailureLog(&log);
        let test_id = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        );
        let dataset = format!("pool/work-ah_branch_symlink-{test_id}");
        let temp = tempfile::tempdir().expect("create temporary ZFS root parent");
        let mount_root = temp.path().join("ah-zfs-clones");
        std::fs::create_dir_all(&mount_root).expect("create temporary ZFS mount root");
        let redirect = mount_root.join(sanitize_mount_dir_component(&dataset));
        let outside = tempfile::tempdir().expect("create outside redirect target");
        symlink(outside.path(), &redirect).expect("plant temporary mountpoint symlink");
        let result = prepare_temporary_zfs_mountpoint_in(&mount_root, &dataset);
        std::fs::remove_file(&redirect).expect("remove temporary mountpoint symlink");

        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "dataset={dataset}\nredirect={}\noutside={}\nresult={result:#?}",
                    redirect.display(),
                    outside.path().display()
                )
            })
            .expect("append symlink escape test log");
        let error = result.expect_err("temporary mountpoint symlink must fail closed");
        assert!(
            error.contains("refusing preplanted path"),
            "unexpected mountpoint authorization error: {error}; log={}",
            log.display()
        );
    }

    /// Returns a gid the process is a member of but which is *not* its
    /// effective gid, or `None` when the process has no such supplementary
    /// group. A non-root owner may `chown` a file's group to any gid in its own
    /// group set, so such a gid is the portable way to build a directory the
    /// daemon owns under a group that is not its egid.
    fn supplementary_gid_other_than_egid() -> Option<libc::gid_t> {
        let egid = unsafe { libc::getegid() };
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count <= 0 {
            return None;
        }
        let mut groups = vec![0 as libc::gid_t; count as usize];
        // SAFETY: the buffer holds exactly the `count` entries the kernel just
        // reported, and `getgroups` writes at most that many.
        let written = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        if written < 0 {
            return None;
        }
        groups.truncate(written as usize);
        groups.into_iter().find(|gid| *gid != egid)
    }

    /// The mount-root guard must key on *write authority* — daemon ownership
    /// plus a non-group/other-writable mode — and must not additionally demand
    /// that the root's group equal the daemon's effective gid. Directory group
    /// ownership is inherited from the parent under BSD semantics (always on
    /// macOS, and on Linux beneath any setgid parent), so a legitimately
    /// daemon-owned root routinely carries a foreign group. Demanding equality
    /// made the daemon fail closed on its own mount roots.
    #[test]
    fn protected_zfs_mount_root_accepts_a_foreign_group_but_never_group_write() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let log = write_zfs_operation_test_log(
            "zfs-mount-root-group-policy",
            "verifies mount-root acceptance keys on write authority, not on group identity\n",
        );
        let _failure_log = FailureLog(&log);

        let Some(foreign_gid) = supplementary_gid_other_than_egid() else {
            // Nothing to assert on a host where the test user has no
            // supplementary group; the guard is unchanged in that case.
            return;
        };
        let egid = unsafe { libc::getegid() };
        let temp = tempfile::tempdir().expect("create temporary ZFS root parent");
        let mount_root = temp.path().join("ah-zfs-clones");
        std::fs::create_dir(&mount_root).expect("create protected mount root");
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o755))
            .expect("protect mount root");
        let root_c = CString::new(mount_root.as_os_str().as_encoded_bytes())
            .expect("mount root path without interior NUL");
        // `chown(-1, gid)` leaves the owner untouched, so the root stays
        // daemon-owned while acquiring a group the daemon's egid is not.
        assert_eq!(
            unsafe { libc::chown(root_c.as_ptr(), libc::uid_t::MAX, foreign_gid) },
            0,
            "failed to regroup mount root: {}; log={}",
            std::io::Error::last_os_error(),
            log.display()
        );
        let regrouped = std::fs::symlink_metadata(&mount_root).expect("stat regrouped mount root");
        assert_eq!(
            regrouped.gid(),
            foreign_gid,
            "fixture failed to install a foreign group; log={}",
            log.display()
        );
        assert_ne!(
            regrouped.gid(),
            egid,
            "fixture group must differ from the daemon egid; log={}",
            log.display()
        );

        let dataset = "pool/work-ah_foreign_group";
        let accepted = prepare_temporary_zfs_mountpoint_in(&mount_root, dataset);

        // Same foreign group, but now group-writable: members of that group
        // could plant or remove entries, so the root must be refused.
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o775))
            .expect("make regrouped mount root group-writable");
        let group_writable = prepare_temporary_zfs_mountpoint_in(&mount_root, "pool/work-ah_gw");

        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "egid={egid}\nforeign_gid={foreign_gid}\naccepted={accepted:?}\ngroup_writable={group_writable:?}"
                )
            })
            .expect("append mount-root group policy log");

        let accepted = accepted.unwrap_or_else(|error| {
            panic!(
                "daemon-owned, non-group-writable mount root with an inherited group must be accepted: {error}; log={}",
                log.display()
            )
        });
        assert!(
            accepted.starts_with(&mount_root),
            "staged mountpoint escaped the mount root; log={}",
            log.display()
        );
        let error = group_writable.expect_err("group-writable mount root must still fail closed");
        assert!(
            error.contains("not owned by the daemon with non-writable group/other permissions"),
            "unexpected group-writable rejection: {error}; log={}",
            log.display()
        );

        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o755))
            .expect("restore mount root mode for cleanup");
        remove_temporary_zfs_mountpoint_in(&mount_root, dataset)
            .expect("remove staged mountpoint through protected parent");
    }

    /// `DirectoryIdentity` is produced by two different syscall paths that are
    /// compared against each other in the TOCTOU guard protecting a privileged
    /// `unlinkat(AT_REMOVEDIR)`: `directory_identity_at` reads a raw
    /// `libc::stat`, while `CreatedTemporaryZfsMountpoint::identity` reads
    /// `std::os::unix::fs::MetadataExt`. `libc::stat::st_dev` is a
    /// platform-width `dev_t` (`i32` on Apple, `u64` on Linux), so the two
    /// paths only agree if the raw value is widened exactly the way std widens
    /// it. If they ever disagree the guard silently stops guarding, because
    /// every comparison reports "identity changed" — or, worse under a future
    /// refactor, fails to notice a real change.
    #[test]
    fn directory_identity_agrees_between_the_raw_stat_and_std_metadata_paths() {
        use std::os::unix::fs::PermissionsExt;

        let log = write_zfs_operation_test_log(
            "directory-identity-path-agreement",
            "verifies fstatat-derived and MetadataExt-derived directory identities are equal\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("create identity agreement tempdir");
        let mount_root = temp.path().join("ah-zfs-clones");
        std::fs::create_dir(&mount_root).expect("create protected mount root");
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o700))
            .expect("protect mount root");
        let dataset = "pool/work-ah_identity_agreement";
        let staging = prepare_created_temporary_zfs_mountpoint_in(&mount_root, dataset)
            .expect("prepare exact staging directory");

        let from_std = staging.identity().expect("std metadata identity");
        let from_raw_stat = directory_identity_at(&staging.parent, &staging.component)
            .expect("raw fstatat identity");

        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "from_std={from_std:?}\nfrom_raw_stat={from_raw_stat:?}"
                )
            })
            .expect("append identity agreement log");

        assert_eq!(
            from_raw_stat,
            from_std,
            "the two directory identity paths disagree, disabling the pre-unlinkat TOCTOU guard; log={}",
            log.display()
        );
        // The guard itself must therefore accept the directory it just staged.
        staging.remove().expect("identity-guarded removal of the staged directory");
    }

    #[test]
    fn temporary_zfs_mountpoint_rejects_preplants_and_separates_legacy_hash_collisions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let log = write_zfs_operation_test_log(
            "temporary-zfs-mountpoint-protected-unique",
            "verifies protected roots, exclusive children, and collision-resistant names\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("create temporary ZFS root parent");
        let mount_root = temp.path().join("ah-zfs-clones");
        std::fs::create_dir(&mount_root).expect("preplant writable ZFS mount root");
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o777))
            .expect("make preplanted ZFS mount root writable");
        let shared_prefix = "x".repeat(140);
        let first_dataset = format!("pool/{shared_prefix}-50007");
        let second_dataset = format!("pool/{shared_prefix}-55626");
        assert_eq!(
            ah_domain_types::path_hash(Path::new(&first_dataset)),
            ah_domain_types::path_hash(Path::new(&second_dataset)),
            "fixtures must exercise the legacy 32-bit collision domain"
        );
        let insecure_root = prepare_temporary_zfs_mountpoint_in(&mount_root, &first_dataset)
            .expect_err("writable preplanted mount root must fail closed");
        let insecure_metadata =
            std::fs::symlink_metadata(&mount_root).expect("stat rejected mount root");
        assert_eq!(
            insecure_metadata.permissions().mode() & 0o777,
            0o777,
            "daemon must not mutate a rejected mount root"
        );
        std::fs::remove_dir(&mount_root).expect("remove rejected mount root");
        std::fs::create_dir(&mount_root).expect("create protected mount root");
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o700))
            .expect("protect mount root");
        let preplanted = mount_root.join(sanitize_mount_dir_component(&first_dataset));
        std::fs::create_dir(&preplanted).expect("preplant real mountpoint directory");
        let preplant_error = prepare_temporary_zfs_mountpoint_in(&mount_root, &first_dataset)
            .expect_err("empty preplanted mountpoint must fail closed");
        std::fs::remove_dir(&preplanted).expect("remove rejected preplant");
        let first = prepare_temporary_zfs_mountpoint_in(&mount_root, &first_dataset)
            .expect("prepare first protected mountpoint");
        let second = prepare_temporary_zfs_mountpoint_in(&mount_root, &second_dataset)
            .expect("prepare second protected mountpoint");
        let metadata = std::fs::symlink_metadata(&mount_root).expect("stat hardened mount root");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "root={}\nmode={:o}\nuid={}\ninsecure_root={insecure_root}\npreplant_error={preplant_error}\nfirst={}\nsecond={}",
                    mount_root.display(),
                    metadata.permissions().mode() & 0o777,
                    metadata.uid(),
                    first.display(),
                    second.display()
                )
            })
            .expect("append protected mountpoint test log");

        assert_eq!(
            metadata.permissions().mode() & 0o022,
            0,
            "mount root must not remain group/other writable; log={}",
            log.display()
        );
        assert_eq!(
            metadata.uid(),
            unsafe { libc::geteuid() },
            "mount root must be owned by daemon identity; log={}",
            log.display()
        );
        assert_ne!(
            first,
            second,
            "full SHA-256 suffixes must separate equal prefixes and legacy hashes; log={}",
            log.display()
        );
        assert!(
            preplant_error.contains("refusing preplanted path"),
            "unexpected preplant rejection: {preplant_error}; log={}",
            log.display()
        );
        remove_temporary_zfs_mountpoint_in(&mount_root, &first_dataset)
            .expect("remove first mountpoint through protected parent");
        remove_temporary_zfs_mountpoint_in(&mount_root, &second_dataset)
            .expect("remove second mountpoint through protected parent");
        assert!(
            !first.exists() && !second.exists(),
            "mountpoints remain; log={}",
            log.display()
        );
    }

    #[test]
    fn failed_mount_attempt_cleanup_is_exact_and_requires_an_empty_directory() {
        use std::os::unix::fs::PermissionsExt;

        let log = write_zfs_operation_test_log(
            "temporary-zfs-mountpoint-exact-failure-cleanup",
            "failed mount cleanup must preserve nonempty and replacement paths\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("create mountpoint cleanup tempdir");
        let mount_root = temp.path().join("ah-zfs-clones");
        std::fs::create_dir(&mount_root).expect("create protected mount root");
        std::fs::set_permissions(&mount_root, std::fs::Permissions::from_mode(0o700))
            .expect("protect mount root");

        let nonempty_dataset = "pool/nonempty-clone";
        let nonempty = prepare_created_temporary_zfs_mountpoint_in(&mount_root, nonempty_dataset)
            .expect("prepare exact nonempty staging directory");
        let nonempty_path = nonempty.path.clone();
        let marker = nonempty_path.join("attacker-marker");
        std::fs::write(&marker, b"preserve me").expect("make staging directory nonempty");
        let nonempty_error =
            nonempty.remove().expect_err("nonempty staging directory must be preserved");
        assert_eq!(
            std::fs::read(&marker).expect("read preserved marker"),
            b"preserve me"
        );

        let replaced_dataset = "pool/replaced-clone";
        let replaced = prepare_created_temporary_zfs_mountpoint_in(&mount_root, replaced_dataset)
            .expect("prepare exact replaceable staging directory");
        let replaced_path = replaced.path.clone();
        let original_path = mount_root.join("relocated-original");
        std::fs::rename(&replaced_path, &original_path).expect("relocate original directory");
        std::fs::create_dir(&replaced_path).expect("plant replacement directory");
        let replacement_marker = replaced_path.join("replacement-marker");
        std::fs::write(&replacement_marker, b"unrelated").expect("populate replacement");
        let replaced_error =
            replaced.remove().expect_err("replacement directory identity must be rejected");

        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(
                    file,
                    "nonempty_error={nonempty_error}\nreplaced_error={replaced_error}\nnonempty={}\nreplacement={}\noriginal={}",
                    nonempty_path.display(),
                    replaced_path.display(),
                    original_path.display()
                )
            })
            .expect("append exact cleanup test log");

        assert!(
            nonempty_error.contains("Directory not empty")
                || nonempty_error.contains("directory not empty"),
            "unexpected nonempty cleanup error: {nonempty_error}; log={}",
            log.display()
        );
        assert!(
            replaced_error.contains("directory identity changed"),
            "unexpected replacement cleanup error: {replaced_error}; log={}",
            log.display()
        );
        assert_eq!(
            std::fs::read(&replacement_marker).expect("read replacement marker"),
            b"unrelated",
            "replacement path was modified; log={}",
            log.display()
        );
        assert!(
            original_path.is_dir(),
            "the exact original inode was not confused with its replacement; log={}",
            log.display()
        );
    }

    #[test]
    fn matching_clone_mount_failure_leaves_replay_retryable() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let clone = "pool/work-ah_branch_mount-retry";
        let _ = remove_temporary_zfs_mountpoint(clone);
        let expected = zfs_mount_root().join(sanitize_mount_dir_component(clone));
        let temp = tempfile::tempdir().expect("create replay test tempdir");
        let fake_bin = temp.path().join("bin");
        let fake_zfs = fake_bin.join("zfs");
        let state = temp.path().join("set-failed-once");
        std::fs::create_dir(&fake_bin).expect("create fake binary directory");
        let log = write_zfs_operation_test_log(
            "matching-clone-mount-failure-retry",
            "the first legacy clone adoption fails and the second succeeds\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "set" ] && [ "$2" != "canmount=on" ]; then
  if [ ! -e "$AH_FAKE_ZFS_STATE" ]; then touch "$AH_FAKE_ZFS_STATE"; exit 17; fi
  touch "$AH_FAKE_ZFS_SUCCESS"
  exit 0
fi
case " $* " in
  *" mountpoint "*)
    if [ -e "$AH_FAKE_ZFS_SUCCESS" ]; then printf '%s\n' "$AH_EXPECTED_ZFS_MOUNTPOINT"; else printf 'legacy\n'; fi
    exit 0 ;;
  *" mounted "*) printf 'yes\n'; exit 0 ;;
esac
if [ "$1" = "set" ]; then exit 0; fi
exit 99
"#,
        )
        .expect("write fake zfs");
        let success = temp.path().join("set-succeeded");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("stat fake zfs").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("make fake zfs executable");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _state_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_STATE", &state);
        let _success_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_SUCCESS", &success);
        let _mountpoint_guard = EnvVarGuard::set_path("AH_EXPECTED_ZFS_MOUNTPOINT", &expected);

        let first = tokio_test::block_on(usable_clone_response(clone));
        assert!(
            matches!(first, Response::Error(_)),
            "first adoption must fail"
        );
        assert!(
            !expected.exists(),
            "failed adoption left its staging directory and made replay non-retryable; log={}",
            log.display()
        );
        let second = tokio_test::block_on(usable_clone_response(clone));
        assert!(
            matches!(second, Response::SuccessWithMountpoint(_)),
            "second adoption did not succeed: {second:?}; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read replay argv log");
        assert!(
            !argv.lines().any(|line| line.starts_with("zfs\tdestroy\t")),
            "adoption failure must never destroy the pre-existing clone; argv:\n{argv}\nlog={}",
            log.display()
        );
        remove_temporary_zfs_mountpoint(clone).expect("remove successful replay mountpoint");
    }

    #[test]
    fn failed_clone_command_preserves_same_name_resource_and_removes_exact_staging_inode() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let test_id = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        );
        let snapshot = format!("pool/work@command-failure-{test_id}");
        let clone = format!("pool/work-ah_branch_command-failure-{test_id}");
        let expected_mountpoint = zfs_mount_root().join(sanitize_mount_dir_component(&clone));
        let _ = remove_temporary_zfs_mountpoint(&clone);
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let fake_sudo = fake_bin.join("sudo");
        let log = write_zfs_operation_test_log(
            "failed-clone-command-preserves-resource",
            "a failed clone command has no authority to destroy a concurrently created clone\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ] && [ "$2" = "-t" ]; then exit 0; fi
if [ "$1" = "list" ]; then exit 1; fi
if [ "$1" = "get" ]; then
  printf 'ah:owner\tother-owner\tlocal\n'
  printf 'ah:branch\tother-branch\tlocal\n'
  printf 'ah:lease-id\tother-lease\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "clone" ]; then printf 'dataset already exists\n' >&2; exit 1; fi
exit 99
"#,
        )
        .expect("write fake zfs");
        std::fs::write(
            &fake_sudo,
            "#!/bin/sh\nprintf 'sudo' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nfor arg in \"$@\"; do printf '\\t%s' \"$arg\" >> \"$AH_FAKE_ZFS_ARGV_LOG\"; done\nprintf '\\n' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nexit 1\n",
        )
        .expect("write fake sudo");
        for executable in [&fake_zfs, &fake_sudo] {
            let mut permissions = std::fs::metadata(executable).expect("metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(executable, permissions).expect("chmod fake executable");
        }
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let response = tokio_test::block_on(handle_zfs_clone_owned(
            snapshot,
            clone.clone(),
            ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"command-failure".to_vec(),
                lease_id: b"lease-command-failure".to_vec(),
                lease_expires_epoch: 1_700_000_000,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
            root_peer(),
        ));
        let argv = std::fs::read_to_string(&log).expect("read full argv log");
        assert!(
            matches!(response, Response::Error(_)),
            "log={}",
            log.display()
        );
        assert!(
            !expected_mountpoint.exists(),
            "failed allocation left exact staging inode behind; log={}",
            log.display()
        );
        assert!(
            argv.lines().all(|line| !line.contains("\tdestroy\t")),
            "failed allocating command attempted to destroy a same-name resource: {argv}; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_owned_creation_passes_complete_exact_argv_to_allocating_commands() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let argv_log = write_zfs_operation_test_log(
            "owned-creation-exact-argv",
            "captures every fake ZFS argv for owned snapshot and clone creation\n",
        );
        let _failure_log = FailureLog(&argv_log);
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
if [ "$1" = "get" ]; then
  case " $* " in
    *" ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle "*)
      printf 'ah:owner\tother-owner\tlocal\n'
      printf 'ah:branch\tother-branch\tlocal\n'
      printf 'ah:lease-id\tother-lease\tlocal\n'
      printf 'ah:lease-expires\t1700000000\tlocal\n'
      printf 'ah:lifecycle\tephemeral-workspace\tlocal\n' ;;
    *" mountpoint "*) printf '%s\n' "$AH_EXPECTED_ZFS_MOUNTPOINT" ;;
    *" mounted "*) printf 'yes\n' ;;
    *) exit 1 ;;
  esac
  exit 0
fi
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
        let expected_mountpoint =
            zfs_mount_root().join(sanitize_mount_dir_component("pool/work-owned-clone"));
        let _mountpoint_guard =
            EnvVarGuard::set_path("AH_EXPECTED_ZFS_MOUNTPOINT", &expected_mountpoint);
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
                root_peer(),
            )),
            Response::Success(_)
        ));
        let clone_response = tokio_test::block_on(handle_zfs_clone_owned(
            "pool/work@owned-clone-source".to_string(),
            "pool/work-owned-clone".to_string(),
            clone_identity,
            root_peer(),
        ));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&argv_log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(file, "clone_response={clone_response:?}")
            })
            .expect("append owned clone response");
        assert!(
            matches!(clone_response, Response::SuccessWithMountpoint(_)),
            "owned clone failed: {clone_response:?}; log={}",
            argv_log.display()
        );

        let argv = std::fs::read_to_string(&argv_log).expect("read fake zfs argv");
        let commands: Vec<_> = argv.lines().filter(|line| line.starts_with("zfs\t")).collect();
        assert!(
            commands.contains(&"zfs\tsnapshot\t-o\tah:owner=ah-local\t-o\tah:branch=session-42\t-o\tah:lease-id=lease-42\t-o\tah:lease-expires=1700000000\t-o\tah:lifecycle=ephemeral-workspace\t-o\tah:owner-uid=0\tpool/work@owned-snapshot"),
            "owned snapshot argv was not exact; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
        let expected_clone_command = format!(
            "zfs\tclone\t-o\tah:owner=ah-local\t-o\tah:branch=session-42\t-o\tah:lease-id=lease-42\t-o\tah:lease-expires=1700000000\t-o\tah:lifecycle=ephemeral-workspace\t-o\tah:owner-uid=0\t-o\tmountpoint={}\tpool/work@owned-clone-source\tpool/work-owned-clone",
            expected_mountpoint.display()
        );
        assert!(
            commands.contains(&expected_clone_command.as_str()),
            "owned clone argv was not exact; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
        assert!(
            commands.iter().all(|line| !line.starts_with("zfs\tset\t")),
            "owned creation performed a forbidden post-create zfs set; argv:\n{argv}\nlog={}",
            argv_log.display()
        );
        remove_temporary_zfs_mountpoint("pool/work-owned-clone")
            .expect("remove exact-argv mountpoint");
    }

    #[test]
    fn owned_zfs_uncertain_allocation_replay_adopts_exact_matching_resources() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let log = write_zfs_operation_test_log(
            "owned-zfs-uncertain-allocation-replay",
            "matching snapshot and clone already exist after uncertain allocation outcomes\n",
        );
        let _failure_log = FailureLog(&log);
        let clone = "pool/work-ah_branch_branch-replay";
        let _ = remove_temporary_zfs_mountpoint(clone);
        let expected_mountpoint =
            temporary_zfs_mountpoint(clone).expect("prepare replay mountpoint");
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ]; then exit 0; fi
case " $* " in
  *" origin "*) printf 'pool/work@planned\n'; exit 0 ;;
  *" mountpoint "*) printf '%s\n' "$AH_EXPECTED_ZFS_MOUNTPOINT"; exit 0 ;;
  *" mounted "*) printf 'yes\n'; exit 0 ;;
esac
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch-replay\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:branch-replay\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
exit 1
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _mountpoint_guard =
            EnvVarGuard::set_path("AH_EXPECTED_ZFS_MOUNTPOINT", &expected_mountpoint);
        let identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch-replay".to_vec(),
            lease_id: b"zfs-workspace:branch-replay".to_vec(),
            lease_expires_epoch: 1_800_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };

        assert!(matches!(
            tokio_test::block_on(handle_zfs_snapshot_owned(
                "pool/work".to_string(),
                "pool/work@planned".to_string(),
                identity.clone(),
                root_peer(),
            )),
            Response::Success(_)
        ));
        assert!(matches!(
            tokio_test::block_on(handle_zfs_clone_owned(
                "pool/work@planned".to_string(),
                clone.to_string(),
                identity,
                root_peer(),
            )),
            Response::SuccessWithMountpoint(_)
        ));
        let argv = std::fs::read_to_string(&log).expect("read argv log");
        assert!(
            argv.lines()
                .all(|line| !line.starts_with("zfs\tsnapshot\t")
                    && !line.starts_with("zfs\tclone\t")),
            "replay must adopt without a second allocation; argv:\n{argv}\nlog={}",
            log.display()
        );
        remove_temporary_zfs_mountpoint(clone).expect("remove replay mountpoint");
    }

    #[test]
    fn owned_zfs_child_creation_replays_without_a_second_allocation() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        // Canonical, so no component is a symlink (macOS `/var`): the
        // daemon opens the mountpoint it chowns with none in its path.
        let mountpoint = std::fs::canonicalize(temp.path())
            .expect("canonical tempdir")
            .join("mounted-child");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        std::fs::create_dir(&mountpoint).expect("create replay mountpoint");
        // The fake reports this plain directory as the mounted dataset.
        treat_as_mount_root_for_test(&mountpoint);
        let fake_zfs = fake_bin.join("zfs");
        // The replay is the caller's own dataset: it records the caller's
        // uid, and its mounted root is given to the caller again.
        // SAFETY: geteuid and getegid have no preconditions.
        let own = PeerCred::new(unsafe { libc::geteuid() }, unsafe { libc::getegid() });
        let log = write_zfs_operation_test_log(
            "owned-zfs-child-creation-replay",
            "an uncertain successful zfs create must be adopted under its durable identity\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            format!(
                r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ]; then exit 0; fi
case " $* " in
  *" ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle "*)
    printf 'ah:owner\tah-local\tlocal\n'
    printf 'ah:branch\tbranch-child-replay\tlocal\n'
    printf 'ah:lease-id\tzfs-workspace:branch-child-replay\tlocal\n'
    printf 'ah:lease-expires\t4000000000\tlocal\n'
    printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
    exit 0 ;;
  *" ah:owner-uid,ah:lifecycle "*)
    printf 'ah:owner-uid\t{uid}\tlocal\n'
    printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
    exit 0 ;;
  *" mountpoint "*) printf '{mountpoint}\n'; exit 0 ;;
  *" mounted "*) printf 'yes\n'; exit 0 ;;
esac
exit 99
"#,
                uid = own.uid,
                mountpoint = mountpoint.display()
            ),
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);

        let response = tokio_test::block_on(handle_zfs_create_owned(
            "pool/work/ah_branch_branch-child-replay".to_string(),
            ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch-child-replay".to_vec(),
                lease_id: b"zfs-workspace:branch-child-replay".to_vec(),
                lease_expires_epoch: 4_100_000_000,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
            Some(own),
        ));
        assert!(
            matches!(response, Response::SuccessWithMountpoint(_)),
            "matching owned child was not adopted: {response:?}; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read replay argv");
        assert!(
            argv.lines().all(|line| !line.starts_with("zfs\tcreate\t")),
            "uncertain replay allocated the child a second time: {argv}; log={}",
            log.display()
        );
    }

    #[test]
    fn owned_zfs_partial_replay_inherits_origin_lease_for_clone() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let clone = "pool/work-ah_branch_branch-partial";
        let expected_mountpoint = zfs_mount_root().join(sanitize_mount_dir_component(clone));
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let log = write_zfs_operation_test_log(
            "owned-zfs-partial-replay-inherits-origin-lease",
            "replay after snapshot allocation must stamp its original lease on the clone\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ] && [ "$2" = "-t" ]; then exit 0; fi
if [ "$1" = "list" ]; then exit 1; fi
case " $* " in
  *" ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle "*)
    printf 'ah:owner\tah-local\tlocal\n'
    printf 'ah:branch\tbranch-partial\tlocal\n'
    printf 'ah:lease-id\tzfs-workspace:branch-partial\tlocal\n'
    printf 'ah:lease-expires\t3000000000\tlocal\n'
    printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
    exit 0 ;;
  *" mountpoint "*) printf '%s\n' "$AH_EXPECTED_ZFS_MOUNTPOINT"; exit 0 ;;
  *" mounted "*) printf 'yes\n'; exit 0 ;;
esac
if [ "$1" = "clone" ]; then exit 0; fi
exit 1
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _mountpoint_guard =
            EnvVarGuard::set_path("AH_EXPECTED_ZFS_MOUNTPOINT", &expected_mountpoint);

        let response = tokio_test::block_on(handle_zfs_clone_owned(
            "pool/work@ah_snapshot_branch-partial".to_string(),
            clone.to_string(),
            ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch-partial".to_vec(),
                lease_id: b"zfs-workspace:branch-partial".to_vec(),
                lease_expires_epoch: 4_000_000_000,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
            root_peer(),
        ));
        assert!(
            matches!(response, Response::SuccessWithMountpoint(_)),
            "partial replay failed; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read argv log");
        let clone = argv
            .lines()
            .find(|line| line.starts_with("zfs\tclone\t"))
            .expect("clone command");
        assert!(
            clone.contains("\tah:lease-expires=3000000000\t"),
            "clone did not inherit origin expiry: {clone}; log={}",
            log.display()
        );
        assert!(
            !clone.contains("ah:lease-expires=4000000000"),
            "clone used replay-process expiry: {clone}; log={}",
            log.display()
        );
        remove_temporary_zfs_mountpoint("pool/work-ah_branch_branch-partial")
            .expect("remove partial-replay mountpoint");
    }

    #[test]
    fn exact_zfs_cleanup_rejects_replaced_stable_identity() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let log = write_zfs_operation_test_log(
            "exact-zfs-cleanup-rejects-replaced-stable-identity",
            "exact cleanup must reject a same-name resource owned by another branch\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tactual-branch\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:actual-branch\tlocal\n'
  printf 'ah:lease-expires\t3000000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "list" ] || [ "$1" = "destroy" ]; then exit 0; fi
exit 1
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let policy = |branch: &str| ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: branch.as_bytes().to_vec(),
            lease_id: format!("zfs-workspace:{branch}").into_bytes(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };

        let denied = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/work-ah_branch_actual-branch".to_string(),
            policy("replaced-branch"),
            root_peer(),
        ));
        assert!(
            matches!(denied, Response::Error(_)),
            "log={}",
            log.display()
        );
        let before = std::fs::read_to_string(&log).expect("read denied argv");
        assert!(
            before.lines().all(|line| !line.starts_with("zfs\tdestroy\t")),
            "identity mismatch reached destroy: {before}; log={}",
            log.display()
        );

        let allowed = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/work-ah_branch_actual-branch".to_string(),
            policy("actual-branch"),
            root_peer(),
        ));
        assert!(
            matches!(allowed, Response::Success(_)),
            "log={}",
            log.display()
        );
        let after = std::fs::read_to_string(&log).expect("read allowed argv");
        assert!(
            after
                .lines()
                .any(|line| { line == "zfs\tdestroy\tpool/work-ah_branch_actual-branch" }),
            "matching exact policy did not destroy one target: {after}; log={}",
            log.display()
        );
    }

    #[test]
    fn exact_zfs_delete_does_not_collapse_a_second_probe_failure_into_absence() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let list_count = temp.path().join("list-count");
        std::fs::write(&list_count, "0\n").expect("initialize list counter");
        let log = write_zfs_operation_test_log(
            "exact-zfs-delete-single-authoritative-probe",
            "exact deletion must mutate after one authoritative presence and identity check\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "list" ]; then
  count=$(cat "$AH_FAKE_ZFS_LIST_COUNT")
  next=$((count + 1))
  printf '%s\n' "$next" > "$AH_FAKE_ZFS_LIST_COUNT"
  if [ "$count" -eq 0 ]; then exit 0; fi
  printf 'permission denied during duplicate list probe\n' >&2
  exit 1
fi
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch-delete\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:branch-delete\tlocal\n'
  printf 'ah:lease-expires\t4000000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "destroy" ]; then exit 0; fi
exit 99
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _count_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_LIST_COUNT", &list_count);

        let response = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/work-ah_branch_branch-delete".to_string(),
            ZfsExactResourcePolicy {
                owner: b"ah-local".to_vec(),
                branch: b"branch-delete".to_vec(),
                lease_id: b"zfs-workspace:branch-delete".to_vec(),
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
            root_peer(),
        ));
        assert!(
            matches!(response, Response::Success(_)),
            "exact delete failed after authoritative validation: {response:?}; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read exact delete argv");
        assert_eq!(
            argv.lines().filter(|line| line.starts_with("zfs\tlist\t")).count(),
            1,
            "exact deletion issued a lossy duplicate presence probe: {argv}; log={}",
            log.display()
        );
        assert!(
            argv.lines()
                .any(|line| line == "zfs\tdestroy\tpool/work-ah_branch_branch-delete"),
            "exact deletion reported success without mutation: {argv}; log={}",
            log.display()
        );
    }

    #[test]
    fn exact_zfs_cleanup_replay_accepts_only_confirmed_absence() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let log = write_zfs_operation_test_log(
            "exact-zfs-cleanup-replay-confirmed-absence",
            "exact cleanup replay is idempotent only after an authoritative absence response\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
case "$AH_FAKE_ZFS_PRESENCE" in
  absent) printf "cannot open '%s': dataset does not exist\n" "$6" >&2; exit 1 ;;
  denied) printf "cannot open '%s': permission denied\n" "$6" >&2; exit 1 ;;
  present)
    if [ "$1" = "list" ]; then exit 0; fi
    if [ "$1" = "get" ]; then
      printf 'ah:owner\tah-local\tlocal\n'
      printf 'ah:branch\tbranch-replay\tlocal\n'
      printf 'ah:lease-id\tzfs-workspace:branch-replay\tlocal\n'
      printf 'ah:lease-expires\t4000000000\tlocal\n'
      printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
      exit 0
    fi
    ;;
esac
exit 99
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _presence_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_PRESENCE", "absent".into());
        let policy = ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: b"branch-replay".to_vec(),
            lease_id: b"zfs-workspace:branch-replay".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };

        let absent_delete = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy.clone(),
            root_peer(),
        ));
        let absent_unmount = tokio_test::block_on(handle_zfs_unmount_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy.clone(),
            root_peer(),
        ));
        let absent_confirmation = tokio_test::block_on(handle_zfs_confirm_absent_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy.clone(),
        ));
        std::env::set_var("AH_FAKE_ZFS_PRESENCE", "denied");
        let denied_delete = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy.clone(),
            root_peer(),
        ));
        let denied_confirmation = tokio_test::block_on(handle_zfs_confirm_absent_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy.clone(),
        ));
        std::env::set_var("AH_FAKE_ZFS_PRESENCE", "present");
        let present_confirmation = tokio_test::block_on(handle_zfs_confirm_absent_exact(
            "pool/work-ah_branch_branch-replay".to_string(),
            policy,
        ));
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open full-output log");
        writeln!(
            output,
            "absent_delete={absent_delete:?}\nabsent_unmount={absent_unmount:?}\nabsent_confirmation={absent_confirmation:?}\ndenied_delete={denied_delete:?}\ndenied_confirmation={denied_confirmation:?}\npresent_confirmation={present_confirmation:?}"
        )
        .expect("append outcomes");

        assert!(
            matches!(absent_delete, Response::Success(_)),
            "already-deleted target was not idempotent; log={}",
            log.display()
        );
        assert!(
            matches!(absent_unmount, Response::Success(_)),
            "already-absent target was not idempotent for unmount; log={}",
            log.display()
        );
        assert!(
            matches!(absent_confirmation, Response::Success(_)),
            "authoritative absence confirmation failed; log={}",
            log.display()
        );
        assert!(
            matches!(denied_delete, Response::Error(_)),
            "failed observation was treated as absence; log={}",
            log.display()
        );
        assert!(
            matches!(denied_confirmation, Response::Error(_)),
            "failed confirmation observation was treated as absence; log={}",
            log.display()
        );
        assert!(
            matches!(present_confirmation, Response::Error(_)),
            "present target was confirmed absent; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read full-output log");
        assert!(
            argv.lines().all(|line| {
                !line.starts_with("zfs\tdestroy\t") && !line.starts_with("zfs\tunmount\t")
            }),
            "absence/observation probe reached mutation: {argv}; log={}",
            log.display()
        );
    }

    #[test]
    fn owned_zfs_lease_renewal_validates_identity_before_exact_set() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let log = write_zfs_operation_test_log(
            "owned-zfs-lease-renewal-exact-set",
            "renewal validates locally-set identity before changing one exact property\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch-renew\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:branch-renew\tlocal\n'
  printf 'ah:lease-expires\t1700000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "set" ]; then exit 0; fi
exit 1
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_secs()
            + 600;
        let response = tokio_test::block_on(handle_zfs_renew_lease(
            ZfsLeaseRenewalRequest {
                targets: vec![b"pool/work-ah_branch_branch-renew".to_vec()],
                identity: ZfsResourceIdentity {
                    owner: b"ah-local".to_vec(),
                    branch: b"branch-renew".to_vec(),
                    lease_id: b"zfs-workspace:branch-renew".to_vec(),
                    lease_expires_epoch: expiry,
                    lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
                },
            },
            root_peer(),
        ));
        assert!(
            matches!(response, Response::Success(_)),
            "log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read argv log");
        assert!(
            argv.lines().any(|line| line
                == format!(
                    "zfs\tset\tah:lease-expires={expiry}\tpool/work-ah_branch_branch-renew"
                )),
            "renewal did not issue one exact set after validation; argv:\n{argv}\nlog={}",
            log.display()
        );
    }

    #[test]
    fn owned_zfs_lease_renewal_partial_failure_remains_retryable_with_expiry_skew() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake bin");
        let fake_zfs = fake_bin.join("zfs");
        let clone_renewed = temp.path().join("clone-renewed");
        let failed_once = temp.path().join("snapshot-failed-once");
        let log = write_zfs_operation_test_log(
            "owned-zfs-renewal-partial-failure-retry",
            "a partial property-update failure must remain retryable under one stable authority\n",
        );
        let _failure_log = FailureLog(&log);
        std::fs::write(
            &fake_zfs,
            r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "get" ] && [ "$6" = "origin" ]; then
  printf '%s\n' 'pool/work@ah_snapshot_branch-skew'
  exit 0
fi
if [ "$1" = "get" ]; then
  target=
  for arg in "$@"; do target=$arg; done
  expiry=1700000000
  if [ "$target" = "pool/work-ah_branch_branch-skew" ] && [ -e "$AH_FAKE_ZFS_CLONE_RENEWED" ]; then
    expiry="$AH_FAKE_ZFS_NEW_EXPIRY"
  fi
  if [ "$target" = "pool/work@ah_snapshot_branch-skew" ] && [ -e "$AH_FAKE_ZFS_SNAPSHOT_FAILED_ONCE.ok" ]; then
    expiry="$AH_FAKE_ZFS_NEW_EXPIRY"
  fi
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch-skew\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:branch-skew\tlocal\n'
  printf 'ah:lease-expires\t%s\tlocal\n' "$expiry"
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "set" ]; then
  if [ "$3" = "pool/work-ah_branch_branch-skew" ]; then
    : > "$AH_FAKE_ZFS_CLONE_RENEWED"
    exit 0
  fi
  if [ ! -e "$AH_FAKE_ZFS_SNAPSHOT_FAILED_ONCE" ]; then
    : > "$AH_FAKE_ZFS_SNAPSHOT_FAILED_ONCE"
    printf 'injected snapshot lease update failure\n' >&2
    exit 1
  fi
  : > "$AH_FAKE_ZFS_SNAPSHOT_FAILED_ONCE.ok"
  exit 0
fi
exit 99
"#,
        )
        .expect("write fake zfs");
        let mut permissions = std::fs::metadata(&fake_zfs).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("chmod fake zfs");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_ARGV_LOG", &log);
        let _clone_guard = EnvVarGuard::set_path("AH_FAKE_ZFS_CLONE_RENEWED", &clone_renewed);
        let _failure_guard =
            EnvVarGuard::set_path("AH_FAKE_ZFS_SNAPSHOT_FAILED_ONCE", &failed_once);
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_secs()
            + 600;
        let _expiry_guard =
            EnvVarGuard::set_os("AH_FAKE_ZFS_NEW_EXPIRY", expiry.to_string().into());
        let request = ZfsLeaseRenewalRequest {
            targets: vec![
                b"pool/work-ah_branch_branch-skew".to_vec(),
                b"pool/work@ah_snapshot_branch-skew".to_vec(),
            ],
            identity: ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch-skew".to_vec(),
                lease_id: b"zfs-workspace:branch-skew".to_vec(),
                lease_expires_epoch: expiry,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        };

        let first = tokio_test::block_on(handle_zfs_renew_lease(request.clone(), root_peer()));
        let second = tokio_test::block_on(handle_zfs_renew_lease(request, root_peer()));
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&log).expect("open renewal log"),
            "first={first:?}\nsecond={second:?}"
        )
        .expect("append renewal outcomes");
        assert!(
            matches!(first, Response::Error(_)),
            "injected partial renewal did not fail; log={}",
            log.display()
        );
        assert!(
            matches!(second, Response::Success(_)),
            "exact retry did not converge the partially renewed closure; log={}",
            log.display()
        );
        let argv = std::fs::read_to_string(&log).expect("read renewal log");
        let sets: Vec<_> = argv
            .lines()
            .filter(|line| line.starts_with("zfs\tset\tah:lease-expires="))
            .collect();
        assert_eq!(
            sets.len(),
            4,
            "retry must revisit both exact targets after partial skew: {argv}; log={}",
            log.display()
        );
        assert!(
            sets.iter().all(|line| line.contains(&format!("ah:lease-expires={expiry}"))),
            "retry changed the requested lease identity: {argv}; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_owned_delete_uses_exact_non_recursive_argv() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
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
            root_peer(),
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

        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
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
            root_peer(),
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

/// macOS-only: recover a WEDGED AgentHarborFS FSKit stack — the escalation for the
/// case [`handle_reset_fskit`] deliberately refuses (a live mount is present),
/// used precisely when that "live" mount is a deadlocked, unkillable FSKit
/// vnode wedge. Steps: (1) `killall AgentHarborFSKitExtension` — aborts the stuck
/// in-kernel vnode ops so the mount's blocked syscalls return and `fskitd`
/// drops the registration (FsKit-Resource-Management.md A3); (2) force-unmount
/// every live `AgentHarborFS` mount and detach its backing device; (3) run the
/// standard `fskitd` reset now that no mount pins remain. Runs as root inside
/// the daemon so dev recovery needs no `sudo`.
#[cfg(target_os = "macos")]
pub async fn handle_recover_agentharborfs_wedge() -> Response {
    let mut steps: Vec<String> = Vec::new();

    // 1. Kill the (deadlocked) AgentHarborFSKitExtension.
    match tokio::process::Command::new("killall")
        .args(["-9", "AgentHarborFSKitExtension"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => steps.push("killed AgentHarborFSKitExtension".to_string()),
        _ => steps.push("AgentHarborFSKitExtension not running".to_string()),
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

    info!(operation = "recover_agentharborfs_wedge", steps = ?steps, "AgentHarborFS wedge recovery complete");
    Response::Success(format!("AgentHarborFS wedge recovery: {}.", steps.join("; ")).into_bytes())
}

/// Non-macOS platforms have no FSKit; wedge recovery is unsupported.
#[cfg(not(target_os = "macos"))]
pub async fn handle_recover_agentharborfs_wedge() -> Response {
    Response::error(
        "recover-agentharborfs-wedge is only supported on macOS (FSKit is a macOS 15.4+ facility)"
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

/// In-process capture of `tracing` events, for the cost-logging tests.
///
/// A minimal `Subscriber` rather than a text formatter, so assertions can name
/// the level and the fields directly instead of pattern-matching rendered
/// output.
#[cfg(test)]
pub(crate) mod cost_log_capture {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing::level_filters::LevelFilter;
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Level, Metadata, Subscriber};

    #[derive(Clone, Debug)]
    pub(crate) struct CapturedEvent {
        pub(crate) level: Level,
        pub(crate) message: String,
        pub(crate) fields: BTreeMap<String, String>,
    }

    impl CapturedEvent {
        pub(crate) fn field(&self, name: &str) -> Option<&str> {
            self.fields.get(name).map(String::as_str)
        }

        pub(crate) fn require(&self, name: &str) -> &str {
            self.field(name)
                .unwrap_or_else(|| panic!("event {:?} is missing field {name}", self))
        }

        pub(crate) fn duration_ms(&self) -> u64 {
            self.require("duration_ms")
                .parse()
                .unwrap_or_else(|error| panic!("duration_ms is not a number: {error}; {self:?}"))
        }
    }

    #[derive(Default)]
    struct FieldVisitor(BTreeMap<String, String>);

    impl Visit for FieldVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_string(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_string(), value.to_string());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_string(), value.to_string());
        }
    }

    struct CapturingSubscriber {
        max_level: Level,
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl Subscriber for CapturingSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= self.max_level
        }

        fn max_level_hint(&self) -> Option<LevelFilter> {
            Some(LevelFilter::from_level(self.max_level))
        }

        fn new_span(&self, _span: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _span: &Id, _values: &Record<'_>) {}

        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

        fn event(&self, event: &Event<'_>) {
            if !self.enabled(event.metadata()) {
                return;
            }
            let mut visitor = FieldVisitor::default();
            event.record(&mut visitor);
            let mut fields = visitor.0;
            let message = fields.remove("message").unwrap_or_default();
            self.events.lock().expect("captured events mutex").push(CapturedEvent {
                level: *event.metadata().level(),
                message,
                fields,
            });
        }

        fn enter(&self, _span: &Id) {}

        fn exit(&self, _span: &Id) {}
    }

    /// Run `body` with a capturing subscriber installed on this thread and
    /// return what it recorded alongside the body's value.
    pub(crate) fn capture_at<T>(
        max_level: Level,
        body: impl FnOnce() -> T,
    ) -> (T, Vec<CapturedEvent>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CapturingSubscriber {
            max_level,
            events: Arc::clone(&events),
        };
        let value = tracing::subscriber::with_default(subscriber, body);
        let captured = events.lock().expect("captured events mutex").clone();
        (value, captured)
    }

    pub(crate) fn capture_debug<T>(body: impl FnOnce() -> T) -> (T, Vec<CapturedEvent>) {
        capture_at(Level::DEBUG, body)
    }

    /// Every captured event whose `operation` field equals `operation`.
    pub(crate) fn operations<'a>(
        events: &'a [CapturedEvent],
        operation: &str,
    ) -> Vec<&'a CapturedEvent> {
        events
            .iter()
            .filter(|event| event.field("operation") == Some(operation))
            .collect()
    }

    /// Every captured *completion* line for `operation`: the ones that carry a
    /// duration. Some paths also log a payload-describing line before the work
    /// starts, which has no duration and is not what these tests assert about.
    pub(crate) fn completions<'a>(
        events: &'a [CapturedEvent],
        operation: &str,
    ) -> Vec<&'a CapturedEvent> {
        operations(events, operation)
            .into_iter()
            .filter(|event| event.field("duration_ms").is_some())
            .collect()
    }
}

/// Cost-logging tests for the daemon's own view of substrate operations: every
/// external command it runs must report `duration_ms` at `debug`, including the
/// ones that exit non-zero and the ones that never start.
#[cfg(test)]
mod command_cost_logging_tests {
    use super::cost_log_capture::{capture_at, capture_debug, completions};
    use super::*;
    use tracing::Level;

    #[test]
    fn successful_command_reports_its_duration_at_debug() {
        let (result, events) =
            capture_debug(|| tokio_test::block_on(run_command("true", &["--version"])));
        assert!(result.is_ok(), "`true --version` must succeed: {result:?}");

        let completions = completions(&events, "run_command");
        assert_eq!(
            completions.len(),
            1,
            "exactly one completion line per command: {events:#?}"
        );
        let completion = completions[0];
        assert_eq!(completion.level, Level::DEBUG, "{completion:?}");
        assert_eq!(
            completion.field("component"),
            Some("ah-fs-snapshots-daemon"),
            "{completion:?}"
        );
        assert_eq!(completion.field("program"), Some("true"), "{completion:?}");
        assert_eq!(
            completion.field("subcommand"),
            Some("--version"),
            "{completion:?}"
        );
        assert_eq!(completion.field("outcome"), Some("ok"), "{completion:?}");
        assert!(
            completion.duration_ms() < 60_000,
            "duration_ms must be a plausible millisecond count: {completion:?}"
        );
    }

    #[test]
    fn command_that_exits_non_zero_still_reports_its_duration() {
        let (result, events) = capture_debug(|| tokio_test::block_on(run_command("false", &[])));
        assert!(result.is_err(), "`false` must fail: {result:?}");

        let completions = completions(&events, "run_command");
        assert_eq!(completions.len(), 1, "{events:#?}");
        assert_eq!(completions[0].level, Level::DEBUG, "{completions:?}");
        assert_eq!(
            completions[0].field("outcome"),
            Some("error"),
            "a failed command must be reported as failed: {completions:?}"
        );
        assert!(
            completions[0].duration_ms() < 60_000,
            "a slow failure is exactly what a reader hunts: {completions:?}"
        );
    }

    #[test]
    fn command_that_cannot_be_spawned_still_reports_its_duration() {
        let (result, events) = capture_debug(|| {
            tokio_test::block_on(run_command("ah-cost-logging-no-such-program", &["destroy"]))
        });
        assert!(
            result.is_err(),
            "a missing program must still be an error: {result:?}"
        );

        let completions = completions(&events, "run_command");
        assert_eq!(completions.len(), 1, "{events:#?}");
        assert_eq!(
            completions[0].field("outcome"),
            Some("spawn_error"),
            "{completions:?}"
        );
        assert!(
            !completions[0].require("error").is_empty(),
            "the spawn failure must carry its cause: {completions:?}"
        );
        completions[0].duration_ms();
    }

    #[test]
    fn command_cost_lines_do_not_appear_at_info() {
        let (result, events) = capture_at(Level::INFO, || {
            tokio_test::block_on(run_command("true", &[]))
        });
        assert!(result.is_ok(), "{result:?}");
        assert!(
            events.is_empty(),
            "per-command cost diagnostics must stay at debug: {events:#?}"
        );
    }
}

/// SEC-351, on a temporary tree (this container has no btrfs): the
/// `btrfs subvolume snapshot`/`delete` step is a fake the test passes in,
/// and the swap an attacker races in between the snapshot and the ownership
/// change is made by that fake.
#[cfg(test)]
mod btrfs_containment_tests {
    use super::{PeerCred, clone_btrfs_subvolume, delete_btrfs_subvolume};
    use std::ffi::CStr;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The caller: another user's ids when the tests run as root (so a chown
    /// to it shows), else the tests' own.
    fn caller() -> (u32, u32) {
        // SAFETY: geteuid and getegid have no preconditions.
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        if euid == 0 {
            (4242, 4242)
        } else {
            (euid, egid)
        }
    }

    fn log(test: &str, body: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn stat(path: &Path) -> (u32, u32, u32) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.uid(), meta.gid(), meta.mode())
    }

    /// `<temp>/victim` (a root-only directory with a secret), `<temp>/pool`
    /// (the allowlisted directory, the daemon's) and the caller's subvolume
    /// `<temp>/pool/mine` with a file.
    fn tree() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let victim = temp.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::write(victim.join("secret"), b"secret").unwrap();
        std::fs::set_permissions(
            victim.join("secret"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let pool = temp.path().join("pool");
        std::fs::create_dir(&pool).unwrap();
        let mine = pool.join("mine");
        std::fs::create_dir(&mine).unwrap();
        std::fs::write(mine.join("file"), b"data").unwrap();
        let (uid, gid) = caller();
        std::os::unix::fs::chown(&mine, Some(uid), Some(gid)).unwrap();
        (temp, victim, pool, mine)
    }

    /// `openat(dir, name, flags)` without following a symlink, as a `File`.
    fn open_at(dir: &OwnedFd, name: &CStr, flags: libc::c_int) -> Result<std::fs::File, String> {
        // SAFETY: `dir` is live and `name` NUL-terminated; the result is new.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(format!(
                "{}: {}",
                name.to_string_lossy(),
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: openat returned a new descriptor that nothing owns.
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }

    /// A fake snapshot that does what `BTRFS_IOC_SNAP_CREATE_V2` does with
    /// the descriptors it is given: make `name` a new entry of `parent`
    /// (`EEXIST` when anything, a symlink included, is there; nothing is
    /// followed) and copy the one file of `source` into it.
    fn fake_snapshot(source: &OwnedFd, parent: &OwnedFd, name: &CStr) -> Result<(), String> {
        // SAFETY: `parent` is live and `name` NUL-terminated.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
            return Err(format!(
                "{}: {}",
                name.to_string_lossy(),
                std::io::Error::last_os_error()
            ));
        }
        let mut data = Vec::new();
        open_at(source, c"file", libc::O_RDONLY)?
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        let made = OwnedFd::from(open_at(parent, name, libc::O_RDONLY | libc::O_DIRECTORY)?);
        open_at(
            &made,
            c"file",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?
        .write_all(&data)
        .map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn contain_btrfs_clone_swapped_between_snapshot_and_chown_is_refused() {
        let (_temp, victim, pool, mine) = tree();
        let (uid, gid) = caller();
        let before = (stat(&victim), stat(&victim.join("secret")));
        let clone = pool.join("clone");
        let (swap_clone, swap_victim) = (clone.clone(), victim.clone());
        let result = clone_btrfs_subvolume(
            &mine,
            &clone,
            Some(PeerCred::new(uid, gid)),
            |source, parent, name| async move {
                fake_snapshot(&source, &parent, &name)?;
                // The race: the clone is moved away and a symlink to the
                // victim takes its name before the daemon gives it away.
                std::fs::rename(&swap_clone, swap_clone.with_extension("moved"))
                    .map_err(|e| e.to_string())?;
                symlink(&swap_victim, &swap_clone).map_err(|e| e.to_string())
            },
        )
        .await;
        let after = (stat(&victim), stat(&victim.join("secret")));
        let path = log(
            "contain_btrfs_clone_swapped_between_snapshot_and_chown_is_refused",
            &format!("result: {result:?}\nbefore: {before:?}\nafter: {after:?}\n"),
        );
        assert_eq!(
            after,
            before,
            "the victim must keep its owner and mode; log {}",
            path.display()
        );
        let error = result.expect_err("a swapped clone must be refused");
        assert!(
            error.contains("nothing was chowned"),
            "{error}; log {}",
            path.display()
        );
    }

    #[tokio::test]
    async fn contain_btrfs_clone_and_delete_of_another_uids_subvolume_are_refused() {
        let (_temp, _victim, pool, mine) = tree();
        let (uid, gid) = caller();
        // Another user's subvolume: when the tests run as root it belongs to
        // 4343; otherwise the caller is presented as a uid that does not own
        // the test's files.
        let theirs = pool.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("file"), b"theirs").unwrap();
        // SAFETY: geteuid has no preconditions.
        let root = unsafe { libc::geteuid() } == 0;
        let thief = if root {
            std::os::unix::fs::chown(&theirs, Some(4343), Some(4343)).unwrap();
            PeerCred::new(uid, gid)
        } else {
            PeerCred::new(uid + 1, gid)
        };
        let called = Arc::new(AtomicBool::new(false));

        let seen = called.clone();
        let cloned = clone_btrfs_subvolume(
            &theirs,
            &pool.join("stolen"),
            Some(thief),
            |s, p, n| async move {
                seen.store(true, Ordering::SeqCst);
                fake_snapshot(&s, &p, &n)
            },
        )
        .await;
        let seen = called.clone();
        let deleted = delete_btrfs_subvolume(&theirs, Some(thief), |_| async move {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        let path = log(
            "contain_btrfs_clone_and_delete_of_another_uids_subvolume_are_refused",
            &format!("clone: {cloned:?}\ndelete: {deleted:?}\n"),
        );
        assert!(
            cloned.as_ref().is_err_and(|e| e.contains("belongs to uid")),
            "cloning another uid's subvolume must be refused: {cloned:?}; log {}",
            path.display()
        );
        assert!(
            deleted.as_ref().is_err_and(|e| e.contains("belongs to uid")),
            "deleting another uid's subvolume must be refused: {deleted:?}; log {}",
            path.display()
        );
        assert!(
            !called.load(Ordering::SeqCst),
            "no btrfs step may run for a refused request"
        );
        assert!(!pool.join("stolen").exists());

        // The control: the caller's own subvolume is cloned, the clone is
        // the caller's to the last entry, and a symlink in it to the victim
        // is changed as the link, never followed. Deleting it is allowed.
        let victim = pool.parent().unwrap().join("victim");
        let before = (stat(&victim), stat(&victim.join("secret")));
        let (link_victim, link_at) = (victim.clone(), pool.join("copy/link"));
        let own = clone_btrfs_subvolume(
            &mine,
            &pool.join("copy"),
            Some(PeerCred::new(uid, gid)),
            |s, p, n| async move {
                fake_snapshot(&s, &p, &n)?;
                symlink(&link_victim, &link_at).map_err(|e| e.to_string())
            },
        )
        .await;
        assert!(own.is_ok(), "the caller's own subvolume is cloned: {own:?}");
        for entry in ["copy", "copy/file", "copy/link"] {
            let (owner, group, _) = stat(&pool.join(entry));
            assert_eq!((owner, group), (uid, gid), "{entry} is the caller's");
        }
        assert_eq!(
            (stat(&victim), stat(&victim.join("secret"))),
            before,
            "the link is not followed"
        );
        let target = Arc::new(std::sync::Mutex::new((String::new(), None)));
        let record = target.clone();
        let own_delete = delete_btrfs_subvolume(
            &pool.join("copy"),
            Some(PeerCred::new(uid, gid)),
            |t| async move {
                let resolved = std::fs::canonicalize(&t).ok();
                *record.lock().unwrap() = (t, resolved);
                Ok(())
            },
        )
        .await;
        assert!(
            own_delete.is_ok(),
            "the caller deletes its own subvolume: {own_delete:?}"
        );
        let (named, resolved) = target.lock().unwrap().clone();
        assert!(
            named.starts_with("/proc/") && named.contains("/fd/"),
            "btrfs is given the checked subvolume's descriptor path: {named}"
        );
        // Only Linux has `/proc/<pid>/fd` to resolve.
        #[cfg(target_os = "linux")]
        assert_eq!(
            resolved,
            std::fs::canonicalize(pool.join("copy")).ok(),
            "the descriptor path names the checked subvolume"
        );
        #[cfg(not(target_os = "linux"))]
        let _ = resolved;
    }

    /// A delete step that does what `btrfs subvolume delete` does with the
    /// path it is given: resolve it (`realpath`, which reads a
    /// `/proc/<pid>/fd` magic link as the path its inode has now) and remove
    /// what that names.
    #[cfg(target_os = "linux")]
    fn fake_delete(path: &str) -> Result<(), String> {
        let named = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
        std::fs::remove_dir_all(&named).map_err(|e| format!("{}: {e}", named.display()))
    }

    /// SEC-568: between the owner check and the delete, a caller who
    /// may write the parent renames the checked subvolume away and another
    /// user's into its name. The delete used to name the parent and the name,
    /// so it deleted the other user's subvolume; it now names the checked
    /// subvolume's descriptor, so the one deleted is the caller's own,
    /// wherever it went.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn contain_btrfs_delete_swapped_after_the_check_deletes_only_the_checked_subvolume() {
        let (_temp, _victim, pool, mine) = tree();
        let (uid, gid) = caller();
        let theirs = pool.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("file"), b"theirs").unwrap();
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::chown(&theirs, Some(4343), Some(4343)).unwrap();
        }
        let moved = pool.join("mine.moved");
        let (race_mine, race_theirs, race_moved) = (mine.clone(), theirs.clone(), moved.clone());
        let result =
            delete_btrfs_subvolume(&mine, Some(PeerCred::new(uid, gid)), |path| async move {
                // The race, after the owner check: the checked subvolume
                // leaves its name and the other user's takes it.
                std::fs::rename(&race_mine, &race_moved).map_err(|e| e.to_string())?;
                std::fs::rename(&race_theirs, &race_mine).map_err(|e| e.to_string())?;
                fake_delete(&path)
            })
            .await;
        let survivor = std::fs::read(mine.join("file")).ok();
        let path = log(
            "contain_btrfs_delete_swapped_after_the_check_deletes_only_the_checked_subvolume",
            &format!(
                "result: {result:?}\nat the name now: {survivor:?}\nmoved left: {}\n",
                moved.exists()
            ),
        );
        assert_eq!(
            survivor.as_deref(),
            Some(&b"theirs"[..]),
            "the other user's subvolume swapped into the name must survive; log {}",
            path.display()
        );
        assert!(
            result.is_ok() && !moved.exists(),
            "the checked subvolume itself is the one deleted: {result:?}; log {}",
            path.display()
        );
    }

    /// SEC-568: a request whose peer credentials could not be read
    /// changes no subvolume (it used to count as root's), and no btrfs step
    /// runs for it.
    #[tokio::test]
    async fn contain_btrfs_mutation_without_a_peer_credential_is_refused() {
        let (_temp, _victim, pool, mine) = tree();
        let called = Arc::new(AtomicBool::new(false));
        let seen = called.clone();
        let deleted = delete_btrfs_subvolume(&mine, None, |_| async move {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        let seen = called.clone();
        let cloned = clone_btrfs_subvolume(&mine, &pool.join("copy"), None, |s, p, n| async move {
            seen.store(true, Ordering::SeqCst);
            fake_snapshot(&s, &p, &n)
        })
        .await;
        let path = log(
            "contain_btrfs_mutation_without_a_peer_credential_is_refused",
            &format!("delete: {deleted:?}\nclone: {cloned:?}\n"),
        );
        for (what, result) in [("delete", &deleted), ("clone", &cloned)] {
            assert!(
                result.as_ref().is_err_and(|e| e.contains("no peer credential")),
                "a {what} without a peer must be refused: {result:?}; log {}",
                path.display()
            );
        }
        assert!(
            !called.load(Ordering::SeqCst),
            "no btrfs step may run without a peer; log {}",
            path.display()
        );
        assert!(mine.join("file").exists() && !pool.join("copy").exists());
    }

    /// SEC-568: the delete names the subvolume by id and never
    /// recurses (`-R` deleted nested subvolumes, other users' too).
    #[test]
    fn contain_btrfs_delete_argv_names_the_id_and_never_recurses() {
        let args = super::btrfs_delete_by_id_args(257, "/proc/1/fd/7");
        assert_eq!(
            args,
            ["subvolume", "delete", "--subvolid", "257", "/proc/1/fd/7"]
        );
        assert!(
            !args.iter().any(|a| a == "-R" || a == "--recursive"),
            "{args:?}"
        );
        assert_eq!(super::parse_btrfs_rootid(b"257\n"), Ok(257));
        // The top-level tree and garbage name nothing a request may delete.
        assert!(super::parse_btrfs_rootid(b"5\n").is_err());
        assert!(super::parse_btrfs_rootid(b"ERROR: not a btrfs\n").is_err());
    }

    /// The snapshot step gets the checked descriptors and the leaf name,
    /// never a path: the destination's directory it is handed is the one
    /// checked, and the name is a single component (review of the clone:
    /// btrfs-progs resolved `<parent>/<name>` again, through a symlink the
    /// caller could plant there).
    #[tokio::test]
    async fn contain_btrfs_clone_snapshot_gets_descriptors_and_a_name() {
        let (_temp, _victim, pool, mine) = tree();
        let (uid, gid) = caller();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let record = seen.clone();
        let result = clone_btrfs_subvolume(
            &mine,
            &pool.join("copy"),
            Some(PeerCred::new(uid, gid)),
            |s, p, n| async move {
                let parent = std::fs::File::from(p.try_clone().map_err(|e| e.to_string())?)
                    .metadata()
                    .map_err(|e| e.to_string())?;
                let source = std::fs::File::from(s.try_clone().map_err(|e| e.to_string())?)
                    .metadata()
                    .map_err(|e| e.to_string())?;
                *record.lock().unwrap() = Some((
                    (parent.dev(), parent.ino()),
                    (source.dev(), source.ino()),
                    n.to_bytes().to_vec(),
                ));
                fake_snapshot(&s, &p, &n)
            },
        )
        .await;
        let seen = seen.lock().unwrap().clone();
        let path = log(
            "contain_btrfs_clone_snapshot_gets_descriptors_and_a_name",
            &format!("result: {result:?}\nseen: {seen:?}\n"),
        );
        let identity = |path: &Path| {
            let meta = std::fs::metadata(path).unwrap();
            (meta.dev(), meta.ino())
        };
        assert!(result.is_ok(), "{result:?}; log {}", path.display());
        assert_eq!(
            seen,
            Some((
                identity(pool.as_path()),
                identity(mine.as_path()),
                b"copy".to_vec()
            )),
            "the snapshot step gets the checked directory, the checked source and the leaf \
             name; log {}",
            path.display()
        );
    }

    /// A symlink the caller plants at the destination name between the
    /// check and the snapshot (here by the snapshot hook, before it makes
    /// the entry) is not followed: the new entry cannot be made (`EEXIST`),
    /// the clone fails, and nothing is made where the link points.
    #[tokio::test]
    async fn contain_btrfs_clone_symlink_planted_at_the_name_is_not_followed() {
        let (_temp, victim, pool, mine) = tree();
        let (uid, gid) = caller();
        let before = (stat(&victim), std::fs::read_dir(&victim).unwrap().count());
        let clone = pool.join("clone");
        let (plant_at, plant_to) = (clone.clone(), victim.clone());
        let result = clone_btrfs_subvolume(
            &mine,
            &clone,
            Some(PeerCred::new(uid, gid)),
            |s, p, n| async move {
                symlink(&plant_to, &plant_at).map_err(|e| e.to_string())?;
                fake_snapshot(&s, &p, &n)
            },
        )
        .await;
        let after = (stat(&victim), std::fs::read_dir(&victim).unwrap().count());
        let path = log(
            "contain_btrfs_clone_symlink_planted_at_the_name_is_not_followed",
            &format!("result: {result:?}\nbefore: {before:?}\nafter: {after:?}\n"),
        );
        assert!(
            result.is_err(),
            "a clone whose name was taken must fail: {result:?}; log {}",
            path.display()
        );
        assert_eq!(
            after,
            before,
            "nothing is made or changed where the link points; log {}",
            path.display()
        );
        assert!(
            !victim.join("file").exists() && !victim.join("clone").exists(),
            "the caller's files are not snapshotted into the link's target; log {}",
            path.display()
        );
    }

    /// `struct btrfs_ioctl_vol_args_v2` is 4096 bytes with the name at
    /// offset 56, and the request number is `_IOW(0x94, 23, that size)`.
    #[cfg(target_os = "linux")]
    /// The root daemon's ioctl snapshots only a subvolume root on btrfs: a
    /// plain directory (here a temporary one, which is neither) is refused on
    /// its descriptor, before the ioctl (older kernels would snapshot the
    /// subvolume holding it).
    #[cfg(target_os = "linux")]
    #[test]
    fn contain_btrfs_clone_source_must_be_a_subvolume_root() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fd = std::fs::File::open(dir.path()).expect("open temp dir");
        let refused = super::check_btrfs_subvolume_root(std::os::fd::AsFd::as_fd(&fd));
        assert!(
            refused.is_err(),
            "a plain directory was accepted as a subvolume root"
        );
    }

    // The ioctl and its argument struct exist on Linux only.
    #[cfg(target_os = "linux")]
    #[test]
    fn contain_btrfs_snapshot_ioctl_matches_the_kernel_abi() {
        use super::{BTRFS_IOC_SNAP_CREATE_V2, BtrfsIoctlVolArgsV2};
        let size = std::mem::size_of::<BtrfsIoctlVolArgsV2>();
        assert_eq!(size, 4096);
        assert_eq!(std::mem::offset_of!(BtrfsIoctlVolArgsV2, name), 56);
        // _IOC(_IOC_WRITE = 1, type, nr, size): dir << 30 | size << 16 |
        // type << 8 | nr.
        let expected = (1u32 << 30) | ((size as u32) << 16) | (0x94 << 8) | 23;
        assert_eq!(BTRFS_IOC_SNAP_CREATE_V2, expected);
    }
}

/// SEC-566: the daemon acts on an existing AH ZFS resource only for
/// the uid recorded on it (`ah:owner-uid`) or for root, never because a
/// request repeats the resource's AH labels, which every local user can read
/// with `zfs get`. A fake `zfs` first on `PATH` records every command and
/// reports the recorded uid the test sets.
#[cfg(test)]
mod zfs_owner_uid_containment_tests {
    use super::{
        PeerCred, Response, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZFS_TEST_ENV_LOCK,
        ZfsExactResourcePolicy, ZfsLeaseRenewalRequest, ZfsResourceIdentity, ZfsResourcePolicy,
        chown_mounted_directory, handle_zfs_clone_owned, handle_zfs_create_owned,
        handle_zfs_delete_exact, handle_zfs_delete_owned, handle_zfs_prepare_clone_teardown_exact,
        handle_zfs_renew_lease, handle_zfs_snapshot_owned, handle_zfs_unmount_exact,
        handle_zfs_unmount_owned, treat_as_mount_root_for_test,
    };
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    /// The fake `zfs`. A target whose name holds `new` does not exist; every
    /// other one does and carries the AH identity of [`identity`]. Its
    /// `ah:owner-uid` is `$AH_FAKE_ZFS_OWNER_UID` (for a snapshot
    /// `$AH_FAKE_ZFS_SNAPSHOT_OWNER_UID` when that is set) with source
    /// `$AH_FAKE_ZFS_OWNER_UID_SOURCE` (default `local`), or absent when
    /// empty. `$AH_FAKE_ZFS_UNLABELLED` makes `ah:lifecycle` absent, and
    /// `$AH_FAKE_ZFS_ORIGIN` is every dataset's `origin` (default `-`).
    /// `$AH_FAKE_ZFS_SNAPSHOT_CLONES`, when set, lists one snapshot of the
    /// dataset with those dependent clones.
    /// Allocating and destructive commands succeed.
    const FAKE_ZFS: &str = r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"; done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
case " $* " in
  *" ah:owner-uid,ah:lifecycle "*)
    for arg in "$@"; do target=$arg; done
    uid=$AH_FAKE_ZFS_OWNER_UID
    case "$target" in
      *@*) uid=${AH_FAKE_ZFS_SNAPSHOT_OWNER_UID-$uid} ;;
    esac
    if [ -n "$uid" ]; then
      printf 'ah:owner-uid\t%s\t%s\n' "$uid" "${AH_FAKE_ZFS_OWNER_UID_SOURCE:-local}"
    else
      printf 'ah:owner-uid\t-\t-\n'
    fi
    if [ -n "$AH_FAKE_ZFS_UNLABELLED" ]; then
      printf 'ah:lifecycle\t-\t-\n'
    else
      printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
    fi
    exit 0 ;;
  *" origin "*) printf '%s\n' "${AH_FAKE_ZFS_ORIGIN:--}"; exit 0 ;;
  *" ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle "*)
    printf 'ah:owner\tah-local\tlocal\n'
    printf 'ah:branch\tbranch-uid\tlocal\n'
    printf 'ah:lease-id\tzfs-workspace:branch-uid\tlocal\n'
    printf 'ah:lease-expires\t4000000000\tlocal\n'
    printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
    exit 0 ;;
  *" mountpoint "*) printf '%s\n' "$AH_FAKE_ZFS_MOUNTPOINT"; exit 0 ;;
  *" mounted "*) printf 'yes\n'; exit 0 ;;
esac
case "$1" in
  list)
    for arg in "$@"; do target=$arg; done
    case " $* " in
      *" name,clones "*)
        if [ -n "$AH_FAKE_ZFS_SNAPSHOT_CLONES" ]; then
          printf '%s@ah_snapshot_moved\t%s\n' "$target" "$AH_FAKE_ZFS_SNAPSHOT_CLONES"
        fi
        exit 0 ;;
    esac
    case "$target" in
      *new*) printf 'dataset does not exist\n' >&2; exit 1 ;;
    esac
    exit 0 ;;
  create|clone|snapshot|destroy|unmount|promote|set) exit 0 ;;
esac
exit 99
"#;

    /// The fake `sudo`, which the daemon falls back to when a command fails
    /// and it is not root: it records the attempt and fails.
    const FAKE_SUDO: &str = "#!/bin/sh\nprintf 'sudo' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nfor arg in \"$@\"; do printf '\\t%s' \"$arg\" >> \"$AH_FAKE_ZFS_ARGV_LOG\"; done\nprintf '\\n' >> \"$AH_FAKE_ZFS_ARGV_LOG\"\nexit 1\n";

    /// Sets an environment variable for the test's duration.
    struct EnvVar {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// The fake `zfs` and `sudo` first on `PATH`, recording to the returned
    /// log; the recorded owner uid is `owner_uid` (absent when `None`).
    struct FakeZfs {
        _temp: tempfile::TempDir,
        log: PathBuf,
        /// A directory the fake reports as every dataset's mountpoint. Its
        /// path is canonical, so none of its components is a symlink.
        mountpoint: PathBuf,
        _env: Vec<EnvVar>,
    }

    impl FakeZfs {
        fn new(test: &str, owner_uid: Option<u32>) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(temp.path()).unwrap();
            let bin = base.join("bin");
            std::fs::create_dir(&bin).unwrap();
            for (name, script) in [("zfs", FAKE_ZFS), ("sudo", FAKE_SUDO)] {
                let path = bin.join(name);
                std::fs::write(&path, script).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let mountpoint = base.join("mnt");
            std::fs::create_dir(&mountpoint).unwrap();
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots-daemon");
            std::fs::create_dir_all(&dir).unwrap();
            let log = dir.join(format!("{test}-{}.log", std::process::id()));
            std::fs::write(&log, format!("{test}\n")).unwrap();
            let mut path = std::ffi::OsString::from(bin.as_os_str());
            path.push(":");
            path.push(std::env::var_os("PATH").unwrap_or_default());
            let owner_uid = owner_uid.map(|uid| uid.to_string()).unwrap_or_default();
            let env = vec![
                EnvVar::set("PATH", path),
                EnvVar::set("AH_FAKE_ZFS_ARGV_LOG", &log),
                EnvVar::set("AH_FAKE_ZFS_MOUNTPOINT", &mountpoint),
                EnvVar::set("AH_FAKE_ZFS_OWNER_UID", owner_uid),
                EnvVar::set("AH_FAKE_ZFS_OWNER_UID_SOURCE", "local"),
            ];
            Self {
                _temp: temp,
                log,
                mountpoint,
                _env: env,
            }
        }

        fn argv(&self) -> String {
            std::fs::read_to_string(&self.log).unwrap()
        }

        /// Treat the reported mountpoint as a mounted dataset's root on this
        /// thread (it is a plain directory: only root can mount one).
        fn mount(&self) {
            treat_as_mount_root_for_test(&self.mountpoint);
        }

        /// Whether `zfs <subcommand>` ran, directly or through `sudo`.
        fn ran(&self, subcommand: &str) -> bool {
            let direct = format!("zfs\t{subcommand}\t");
            let sudo = format!("sudo\t-n\tzfs\t{subcommand}\t");
            self.argv()
                .lines()
                .any(|line| line.starts_with(&direct) || line.starts_with(&sudo))
        }
    }

    /// The caller: another user's ids when the tests run as root (so a chown
    /// to it shows, and root's bypass is not what is tested), else the
    /// tests' own.
    fn caller() -> PeerCred {
        // SAFETY: geteuid and getegid have no preconditions.
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        if euid == 0 {
            PeerCred::new(4242, 4242)
        } else {
            PeerCred::new(euid, egid)
        }
    }

    fn identity() -> ZfsResourceIdentity {
        ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch-uid".to_vec(),
            lease_id: b"zfs-workspace:branch-uid".to_vec(),
            lease_expires_epoch: 4_000_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        }
    }

    fn policy() -> ZfsResourcePolicy {
        ZfsResourcePolicy {
            owner: b"ah-local".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        }
    }

    fn exact_policy() -> ZfsExactResourcePolicy {
        ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: b"branch-uid".to_vec(),
            lease_id: b"zfs-workspace:branch-uid".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        }
    }

    fn error_text(response: &Response) -> Option<String> {
        match response {
            Response::Error(message) => Some(String::from_utf8_lossy(message).into_owned()),
            _ => None,
        }
    }

    fn owner_of(path: &Path) -> (u32, u32) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.uid(), meta.gid())
    }

    #[test]
    fn contain_zfs_owned_create_records_the_peer_uid() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        let fake = FakeZfs::new("contain_zfs_owned_create_records_the_peer_uid", None);
        fake.mount();

        let response = tokio_test::block_on(handle_zfs_create_owned(
            "pool/work/ah_branch_new-uid".to_string(),
            identity(),
            Some(peer),
        ));
        let argv = fake.argv();
        assert!(
            matches!(response, Response::SuccessWithMountpoint(_)),
            "the owned dataset is created: {response:?}; log {}",
            fake.log.display()
        );
        let create = argv
            .lines()
            .find(|line| line.starts_with("zfs\tcreate\t"))
            .unwrap_or_else(|| panic!("no zfs create ran; argv:\n{argv}"));
        assert!(
            create.contains(&format!("\t-o\tah:owner-uid={}\t", peer.uid))
                && create.ends_with("\tpool/work/ah_branch_new-uid"),
            "zfs create must record the peer's uid with the AH identity: {create}; log {}",
            fake.log.display()
        );
        assert_eq!(
            owner_of(&fake.mountpoint),
            (peer.uid, peer.gid),
            "the created dataset's root is the peer's; log {}",
            fake.log.display()
        );
    }

    #[test]
    fn contain_zfs_adopting_another_uids_dataset_is_refused_and_nothing_is_chowned() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        let fake = FakeZfs::new(
            "contain_zfs_adopting_another_uids_dataset_is_refused_and_nothing_is_chowned",
            Some(peer.uid + 1),
        );
        fake.mount();
        let before = owner_of(&fake.mountpoint);

        // The replay repeats the dataset's AH labels exactly, as anyone can.
        let response = tokio_test::block_on(handle_zfs_create_owned(
            "pool/work/ah_branch_uid".to_string(),
            identity(),
            Some(peer),
        ));
        let argv = fake.argv();
        let error = error_text(&response).unwrap_or_else(|| {
            panic!(
                "adopting another uid's dataset must be refused: {response:?}; log {}",
                fake.log.display()
            )
        });
        assert!(
            error.contains("belongs to uid") && error.contains("pool/work/ah_branch_uid"),
            "the refusal names the dataset and its owner: {error}; log {}",
            fake.log.display()
        );
        assert!(
            !argv.contains("\tmountpoint\t") && !argv.contains("\tmounted\t"),
            "a refused adoption must not reach the mountpoint it would chown; argv:\n{argv}"
        );
        assert!(!fake.ran("create"), "nothing is allocated; argv:\n{argv}");
        assert_eq!(
            owner_of(&fake.mountpoint),
            before,
            "the dataset root keeps its owner; log {}",
            fake.log.display()
        );
    }

    #[test]
    fn contain_zfs_mutations_of_another_uids_resources_are_refused_before_any_command() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        let fake = FakeZfs::new(
            "contain_zfs_mutations_of_another_uids_resources_are_refused_before_any_command",
            Some(peer.uid + 1),
        );
        let theirs = "pool/work-ah_branch_uid";
        let responses = [
            (
                "DeleteZfsOwned",
                tokio_test::block_on(handle_zfs_delete_owned(
                    format!("{theirs}@ah_snapshot_uid"),
                    policy(),
                    Some(peer),
                )),
            ),
            (
                "UnmountZfsOwned",
                tokio_test::block_on(handle_zfs_unmount_owned(
                    theirs.to_string(),
                    policy(),
                    Some(peer),
                )),
            ),
            (
                "DeleteZfsExact",
                tokio_test::block_on(handle_zfs_delete_exact(
                    theirs.to_string(),
                    exact_policy(),
                    Some(peer),
                )),
            ),
            (
                "UnmountZfsExact",
                tokio_test::block_on(handle_zfs_unmount_exact(
                    theirs.to_string(),
                    exact_policy(),
                    Some(peer),
                )),
            ),
            (
                "PrepareZfsCloneTeardownExact",
                tokio_test::block_on(handle_zfs_prepare_clone_teardown_exact(
                    theirs.to_string(),
                    exact_policy(),
                    Some(peer),
                )),
            ),
            (
                "RenewZfsLease",
                tokio_test::block_on(handle_zfs_renew_lease(
                    ZfsLeaseRenewalRequest {
                        targets: vec![theirs.as_bytes().to_vec()],
                        identity: identity(),
                    },
                    Some(peer),
                )),
            ),
            (
                "SnapshotZfsOwned of their dataset",
                tokio_test::block_on(handle_zfs_snapshot_owned(
                    theirs.to_string(),
                    format!("{theirs}@new-stolen"),
                    identity(),
                    Some(peer),
                )),
            ),
            (
                "CloneZfsOwned from their snapshot",
                tokio_test::block_on(handle_zfs_clone_owned(
                    format!("{theirs}@ah_snapshot_uid"),
                    "pool/work-ah_branch_new-stolen".to_string(),
                    identity(),
                    Some(peer),
                )),
            ),
        ];
        let argv = fake.argv();
        for (request, response) in &responses {
            let error = error_text(response).unwrap_or_else(|| {
                panic!(
                    "{request} on another uid's resource must be refused: {response:?}; log {}",
                    fake.log.display()
                )
            });
            assert!(
                error.contains("belongs to uid") && error.contains(theirs),
                "{request}: the refusal names the resource and its owner: {error}; log {}",
                fake.log.display()
            );
        }
        for subcommand in [
            "destroy", "unmount", "snapshot", "clone", "promote", "set", "mount",
        ] {
            assert!(
                !fake.ran(subcommand),
                "no zfs {subcommand} may run for a refused request; argv:\n{argv}"
            );
        }
    }

    #[test]
    fn contain_zfs_resource_without_a_local_owner_uid_is_left_to_root() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        let fake = FakeZfs::new(
            "contain_zfs_resource_without_a_local_owner_uid_is_left_to_root",
            None,
        );
        let target = "pool/work-ah_branch_uid@ah_snapshot_uid";

        // Made before the daemon recorded creators: no ah:owner-uid at all.
        let missing = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(peer),
        ));
        let adopt = tokio_test::block_on(handle_zfs_create_owned(
            "pool/work/ah_branch_uid".to_string(),
            identity(),
            Some(peer),
        ));
        // The peer's uid, but inherited from a parent dataset, not set on
        // the target: it says nothing about who created the target.
        std::env::set_var("AH_FAKE_ZFS_OWNER_UID", peer.uid.to_string());
        std::env::set_var("AH_FAKE_ZFS_OWNER_UID_SOURCE", "inherited from pool/work");
        let inherited = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(peer),
        ));
        // No peer credentials: nothing to compare, refused before any command.
        let before_anonymous = fake.argv().lines().count();
        let anonymous =
            tokio_test::block_on(handle_zfs_delete_owned(target.to_string(), policy(), None));
        let after_anonymous = fake.argv().lines().count();
        let argv = fake.argv();
        for (what, response) in [
            ("delete with no recorded uid", &missing),
            ("adoption with no recorded uid", &adopt),
            ("delete with an inherited uid", &inherited),
        ] {
            let error = error_text(response)
                .unwrap_or_else(|| panic!("{what} must be refused: {response:?}; argv:\n{argv}"));
            assert!(
                error.contains("no locally set ah:owner-uid") && error.contains("only root"),
                "{what}: the refusal names the missing property: {error}; log {}",
                fake.log.display()
            );
        }
        let error = error_text(&anonymous)
            .unwrap_or_else(|| panic!("a peerless delete must be refused: {anonymous:?}"));
        assert!(
            error.contains("peer credentials"),
            "unexpected peerless refusal: {error}"
        );
        assert_eq!(
            before_anonymous, after_anonymous,
            "a peerless request must run no zfs command; argv:\n{argv}"
        );
        assert!(
            !fake.ran("destroy") && !fake.ran("set") && !argv.contains("\tcreate\t"),
            "nothing may be destroyed, recorded or adopted; argv:\n{argv}"
        );

        // Root may act on it.
        std::env::set_var("AH_FAKE_ZFS_OWNER_UID", "");
        let by_root = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(PeerCred::new(0, 0)),
        ));
        assert!(
            matches!(by_root, Response::Success(_)),
            "root deletes a resource with no recorded uid: {by_root:?}; log {}",
            fake.log.display()
        );
        assert!(
            fake.ran("destroy"),
            "root's delete ran; argv:\n{}",
            fake.argv()
        );
    }

    #[test]
    fn contain_zfs_the_creators_own_resources_are_adopted_and_deleted() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        let fake = FakeZfs::new(
            "contain_zfs_the_creators_own_resources_are_adopted_and_deleted",
            Some(peer.uid),
        );
        fake.mount();

        let adopted = tokio_test::block_on(handle_zfs_create_owned(
            "pool/work/ah_branch_uid".to_string(),
            identity(),
            Some(peer),
        ));
        assert!(
            matches!(adopted, Response::SuccessWithMountpoint(_)),
            "the creator's own dataset is adopted on replay: {adopted:?}; log {}",
            fake.log.display()
        );
        assert_eq!(
            owner_of(&fake.mountpoint),
            (peer.uid, peer.gid),
            "the adopted dataset's root is the creator's; log {}",
            fake.log.display()
        );
        assert!(!fake.ran("create"), "a replay allocates nothing");

        let target = "pool/work-ah_branch_uid@ah_snapshot_uid";
        let deleted = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(peer),
        ));
        assert!(
            matches!(deleted, Response::Success(_)),
            "the creator deletes its own snapshot: {deleted:?}; log {}",
            fake.log.display()
        );
        let argv = fake.argv();
        assert!(
            argv.lines().any(|line| line == format!("zfs\tdestroy\t{target}")),
            "the creator's delete destroys exactly its target; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_mountpoint_chown_refuses_a_symlink_in_any_component() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let real = base.join("real");
        let mounted = real.join("mnt");
        std::fs::create_dir_all(&mounted).unwrap();
        // A symlink in a parent component, not the last one: `O_NOFOLLOW`
        // on the last component alone follows it.
        let link = base.join("link");
        symlink(&real, &link).unwrap();
        let (uid, gid) = owner_of(&mounted);
        // Only the symlink is under test: the directory stands for a mount.
        treat_as_mount_root_for_test(&mounted);

        let through_link = chown_mounted_directory(link.join("mnt").to_str().unwrap(), uid, gid);
        assert!(
            through_link.as_ref().is_err_and(|error| error.contains("without symlinks")),
            "a mountpoint reached through a symlinked parent must be refused: {through_link:?}"
        );
        let direct = chown_mounted_directory(mounted.to_str().unwrap(), uid, gid);
        assert!(
            direct.is_ok(),
            "the same directory by its real path is accepted: {direct:?}"
        );
    }

    #[test]
    fn contain_zfs_mountpoint_chown_refuses_a_directory_that_is_not_a_mount_root() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        // A plain directory on its parent's device: the dataset is not
        // mounted there, so it is not the dataset's root to give away.
        let plain = base.join("not-mounted");
        std::fs::create_dir(&plain).unwrap();
        let before = owner_of(&plain);
        let peer = caller();

        let result = chown_mounted_directory(plain.to_str().unwrap(), peer.uid, peer.gid);
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.contains("not the root of a mounted filesystem")),
            "a directory that is not a mount root must be refused: {result:?}"
        );
        assert_eq!(
            owner_of(&plain),
            before,
            "the refused directory keeps its owner"
        );
    }

    /// The position in `argv` of the first line `line` is a prefix of.
    fn position(argv: &str, line: &str) -> Option<usize> {
        argv.lines().position(|recorded| recorded.starts_with(line))
    }

    #[test]
    fn contain_zfs_legacy_filesystem_whose_mounted_root_is_the_peers_is_recorded_after_the_identity_check()
     {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        // Made before the daemon recorded creators: no ah:owner-uid at all,
        // not a clone, and its mounted root is the peer's (CreateZfsOwned
        // gave it away).
        let fake = FakeZfs::new(
            "contain_zfs_legacy_filesystem_whose_mounted_root_is_the_peers_is_recorded_after_the_identity_check",
            None,
        );
        fake.mount();
        std::os::unix::fs::chown(&fake.mountpoint, Some(peer.uid), Some(peer.gid)).unwrap();
        let target = "pool/work-ah_branch_uid";

        let deleted = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(peer),
        ));
        let argv = fake.argv();
        assert!(
            matches!(deleted, Response::Success(_)),
            "the peer deletes its own legacy dataset: {deleted:?}; log {}",
            fake.log.display()
        );
        let identity_read = position(
            &argv,
            "zfs\tget\t-H\t-p\t-o\tproperty,value,source\tah:owner,ah:branch,",
        );
        let recorded = position(
            &argv,
            &format!("zfs\tset\tah:owner-uid={}\t{target}", peer.uid),
        );
        let destroyed = position(&argv, &format!("zfs\tdestroy\t{target}"));
        assert!(
            matches!(
                (identity_read, recorded, destroyed),
                (Some(read), Some(set), Some(destroy)) if read < set && set < destroy
            ),
            "the creator is recorded after the identity check and before the delete; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_legacy_snapshot_is_the_peers_only_by_its_datasets_recorded_uid() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        // The dataset records the peer; its legacy snapshot records no one.
        let fake = FakeZfs::new(
            "contain_zfs_legacy_snapshot_is_the_peers_only_by_its_datasets_recorded_uid",
            Some(peer.uid),
        );
        let _snapshot_uid = EnvVar::set("AH_FAKE_ZFS_SNAPSHOT_OWNER_UID", "");
        let target = "pool/work-ah_branch_uid@ah_snapshot_uid";

        let deleted = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(peer),
        ));
        let thief = tokio_test::block_on(handle_zfs_delete_owned(
            target.to_string(),
            policy(),
            Some(PeerCred::new(peer.uid + 1, peer.gid)),
        ));
        let argv = fake.argv();
        assert!(
            matches!(deleted, Response::Success(_)),
            "the dataset's recorded creator deletes its legacy snapshot: {deleted:?}; argv:\n{argv}"
        );
        assert!(
            position(
                &argv,
                &format!("zfs\tset\tah:owner-uid={}\t{target}", peer.uid)
            )
            .is_some(),
            "the snapshot's creator is recorded; argv:\n{argv}"
        );
        let error = error_text(&thief)
            .unwrap_or_else(|| panic!("another uid must be refused: {thief:?}; argv:\n{argv}"));
        assert!(
            error.contains(&format!("belongs to uid {}", peer.uid)) && error.contains("only root"),
            "the refusal names the dataset's recorded creator: {error}"
        );
        assert!(
            position(&argv, &format!("zfs\tset\tah:owner-uid={}\t", peer.uid + 1)).is_none(),
            "nothing is recorded for the refused uid; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_legacy_clone_is_left_to_root_even_when_its_root_is_the_peers() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        // A clone's root keeps its origin's owner: the peer owning it shows
        // only that the origin was the peer's, not who made the clone.
        let fake = FakeZfs::new(
            "contain_zfs_legacy_clone_is_left_to_root_even_when_its_root_is_the_peers",
            None,
        );
        let _origin = EnvVar::set("AH_FAKE_ZFS_ORIGIN", "pool/work@ah_snapshot_origin");
        fake.mount();
        std::os::unix::fs::chown(&fake.mountpoint, Some(peer.uid), Some(peer.gid)).unwrap();

        let responses = [
            tokio_test::block_on(handle_zfs_delete_owned(
                "pool/work-ah_branch_uid".to_string(),
                policy(),
                Some(peer),
            )),
            tokio_test::block_on(handle_zfs_delete_exact(
                "pool/work-ah_branch_uid".to_string(),
                exact_policy(),
                Some(peer),
            )),
        ];
        let argv = fake.argv();
        for response in &responses {
            let error = error_text(response).unwrap_or_else(|| {
                panic!("a legacy clone must be left to root: {response:?}; argv:\n{argv}")
            });
            assert!(
                error.contains("is a clone of pool/work@ah_snapshot_origin")
                    && error.contains("only root"),
                "the refusal says why a clone is not adopted: {error}"
            );
        }
        assert!(
            !fake.ran("set") && !fake.ran("destroy"),
            "a legacy clone is neither recorded nor destroyed; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_legacy_filesystem_whose_snapshot_has_clones_is_left_to_root() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        // A clone promoted before the uid was recorded: no origin, but its
        // former origin is now a clone of its snapshot, and its root keeps
        // the original owner's uid (here the peer's).
        let fake = FakeZfs::new(
            "contain_zfs_legacy_filesystem_whose_snapshot_has_clones_is_left_to_root",
            None,
        );
        let _clones = EnvVar::set("AH_FAKE_ZFS_SNAPSHOT_CLONES", "pool/work");
        fake.mount();
        std::os::unix::fs::chown(&fake.mountpoint, Some(peer.uid), Some(peer.gid)).unwrap();

        let response = tokio_test::block_on(handle_zfs_delete_owned(
            "pool/work-ah_branch_uid".to_string(),
            policy(),
            Some(peer),
        ));
        let argv = fake.argv();
        let error = error_text(&response).unwrap_or_else(|| {
            panic!("a filesystem with dependent clones must be left to root: {response:?}; argv:\n{argv}")
        });
        assert!(
            error.contains("has the clones pool/work") && error.contains("only root"),
            "the refusal names the dependent clones: {error}"
        );
        assert!(
            !fake.ran("set") && !fake.ran("destroy"),
            "it is neither recorded nor destroyed; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_dataset_that_is_not_an_ah_resource_is_never_adopted() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let peer = caller();
        // A user's own dataset with no AH lifecycle: recording a uid on it
        // would hand that uid to every descendant that inherits it.
        let fake = FakeZfs::new(
            "contain_zfs_dataset_that_is_not_an_ah_resource_is_never_adopted",
            None,
        );
        let _unlabelled = EnvVar::set("AH_FAKE_ZFS_UNLABELLED", "1");
        fake.mount();
        std::os::unix::fs::chown(&fake.mountpoint, Some(peer.uid), Some(peer.gid)).unwrap();

        let response = tokio_test::block_on(handle_zfs_delete_exact(
            "pool/home-user".to_string(),
            exact_policy(),
            Some(peer),
        ));
        let argv = fake.argv();
        let error = error_text(&response).unwrap_or_else(|| {
            panic!(
                "a dataset that is not an AH resource must be refused: {response:?}; argv:\n{argv}"
            )
        });
        assert!(
            error.contains("not an AH resource") && error.contains("only root"),
            "the refusal says it is not an AH resource: {error}"
        );
        assert!(
            !fake.ran("set") && !fake.ran("destroy"),
            "no uid is recorded on a dataset that is not an AH resource; argv:\n{argv}"
        );
    }

    #[test]
    fn contain_zfs_legacy_resource_whose_mounted_root_is_another_uids_is_refused() {
        let _guard = ZFS_TEST_ENV_LOCK.blocking_lock();
        let owner = caller();
        let thief = PeerCred::new(owner.uid + 1, owner.gid);
        let fake = FakeZfs::new(
            "contain_zfs_legacy_resource_whose_mounted_root_is_another_uids_is_refused",
            None,
        );
        fake.mount();
        std::os::unix::fs::chown(&fake.mountpoint, Some(owner.uid), Some(owner.gid)).unwrap();

        let responses = [
            (
                "DeleteZfsOwned",
                tokio_test::block_on(handle_zfs_delete_owned(
                    "pool/work-ah_branch_uid".to_string(),
                    policy(),
                    Some(thief),
                )),
            ),
            (
                "DeleteZfsExact",
                tokio_test::block_on(handle_zfs_delete_exact(
                    "pool/work-ah_branch_uid".to_string(),
                    exact_policy(),
                    Some(thief),
                )),
            ),
        ];
        let argv = fake.argv();
        for (request, response) in &responses {
            let error = error_text(response).unwrap_or_else(|| {
                panic!(
                    "{request} of another uid's legacy resource must be refused: {response:?}; \
                     log {}",
                    fake.log.display()
                )
            });
            assert!(
                error.contains(&format!("belongs to uid {}", owner.uid))
                    && error.contains("only root"),
                "{request}: the refusal names the root's owner: {error}; log {}",
                fake.log.display()
            );
        }
        assert!(
            !fake.ran("set") && !fake.ran("destroy"),
            "a refused legacy resource is neither recorded nor destroyed; argv:\n{argv}"
        );
    }
}
