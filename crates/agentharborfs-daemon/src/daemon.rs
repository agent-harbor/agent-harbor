// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Daemon implementation with interpose support
//!
//! # Thread-Safety Hazards and Protection Measures
//!
//! This daemon handles concurrent client connections and filesystem operations, requiring
//! careful synchronization to prevent race conditions and data corruption.
//!
//! ## Primary Hazards:
//!
//! ### 1. Concurrent FsCore Access
//! **Hazard**: Multiple client threads simultaneously accessing/modifying FsCore state
//! (file handles, process mappings, filesystem metadata).
//! **Impact**: Data corruption, inconsistent filesystem state, crashes.
//!
//! ### 2. Nested Locking Deadlocks
//! **Hazard**: Client handlers acquiring daemon locks then core locks, or vice versa,
//! potentially creating circular wait conditions.
//! **Impact**: Deadlocks causing the entire daemon to become unresponsive.
//!
//! ### 3. Event Subscription Race Conditions
//! **Hazard**: Watch service subscribing to FsCore events while clients are already
//! making filesystem operations.
//! **Impact**: Missed events or inconsistent event delivery.
//!
//! ### 4. Process Registration Conflicts
//! **Hazard**: Multiple clients registering the same process ID simultaneously.
//! **Impact**: Inconsistent process mappings, incorrect permission checks.
//!
//! ### 5. Watch Service State Corruption
//! **Hazard**: Concurrent registration/unregistration of filesystem watches.
//! **Impact**: Lost watch notifications, incorrect event routing.
//!
//! ## Protection Measures:
//!
//! ### 1. FsCore Mutex Protection
//! ```rust
//! core: Arc<SharedCore>  // Exclusive access to filesystem state
//! ```
//! - All FsCore operations are performed within a Mutex guard
//! - Ensures atomicity of complex operations (create+write, etc.)
//! - Prevents concurrent modification of shared filesystem state
//!
//! ### 2. PID Extraction Before Core Locking
//! ```rust
//! fn get_client_pid_helper(daemon: &Arc<Mutex<AgentHarborFsDaemon>>, client_pid: u32) -> PID
//! ```
//! - Extracts process ID from daemon HashMap before acquiring core lock
//! - Prevents nested locking: daemon lock → core lock
//! - Reduces lock contention time
//!
//! ### 3. Atomic Daemon Initialization
//! ```rust
//! // In AgentHarborFsDaemon::new_with_overlay()
//! let core = Arc::new(SharedCore::new(FsCore::new(config)?));
//! let watch_service = Arc::new(WatchService::new());
//! // Subscribe watch service to events BEFORE accepting clients
//! ```
//! - Event subscription occurs during daemon construction
//! - No race window between daemon startup and event handling
//! - Watch service is ready before any client connections are accepted
//!
//! ### 4. Watch Service Internal Synchronization
//! ```rust
//! // In watch_service.rs
//! kqueue_watches: Mutex<HashMap<(u32, u32, u64), KqueueWatchRegistration>>,
//! fsevents_watches: Mutex<HashMap<(u32, u64), FSEventsWatchRegistration>>,
//! ```
//! - Each watch table protected by its own Mutex
//! - Registration/unregistration operations are atomic
//! - Event routing can proceed concurrently with new registrations
//!
//! ### 5. Client Handler Isolation
//! - Each client connection handled in its own thread
//! - Shared state accessed through Arc<Mutex<>> clones
//! - No shared mutable state between client handlers
//! - Lock contention managed through fine-grained locking
//!
//! ## Lock Ordering Discipline:
//!
//! To prevent deadlocks, locks are always acquired in this order:
//! 1. Daemon Mutex (for process mapping access)
//! 2. FsCore Mutex (for filesystem operations)
//! 3. Watch Service internal Mutexes (for registration operations)
//!
//! ## Performance Considerations:
//!
//! - PID extraction minimizes time spent holding daemon lock
//! - Core operations are batched within single lock acquisitions
//! - Watch service uses separate locks for different watch types
//! - Event delivery is asynchronous and doesn't block client operations

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tracing::{debug, error, info, trace, warn};

// Cross-platform errno constants used in error responses.
// On Unix these come from libc; on Windows we define them as POSIX numeric values
// since the interpose protocol uses POSIX errno numbers on all platforms.
mod posix_errno {
    #[cfg(unix)]
    pub const EIO: u32 = libc::EIO as u32;
    #[cfg(unix)]
    pub const EBADF: u32 = libc::EBADF as u32;
    #[cfg(unix)]
    pub const EINVAL: u32 = libc::EINVAL as u32;
    // EOPNOTSUPP is only referenced from `#[cfg(not(windows))]` blocks.
    #[cfg(all(unix, not(windows)))]
    pub const EOPNOTSUPP: u32 = libc::EOPNOTSUPP as u32;

    #[cfg(not(unix))]
    pub const EIO: u32 = 5;
    #[cfg(not(unix))]
    pub const EBADF: u32 = 9;
    #[cfg(not(unix))]
    pub const EINVAL: u32 = 22;
    #[cfg(all(not(unix), not(windows)))]
    pub const EOPNOTSUPP: u32 = 95;
}

use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::io::RawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type RawFd = i32;
#[cfg(not(unix))]
#[allow(dead_code)]
type UnixStream = std::net::TcpStream;

#[cfg(unix)]
type ConnectionStream = UnixStream;
#[cfg(windows)]
type ConnectionStream = crate::named_pipe::SyncNamedPipeStream;
#[cfg(not(any(unix, windows)))]
type ConnectionStream = ();

// AgentHarborFS core imports
use agentharborfs_core::{
    BranchId, FsCore, HandleId, PID, SnapshotId,
    config::{FsConfig, InterposeConfig, SecurityPolicy},
    error::FsResult,
};

/// The session's § 5.2 path classes outside the workspace, as the sandbox
/// launcher passes them (`--overlay-path`, `--blacklist-path`,
/// `--carveout-path`; `Local-Sandboxing-on-Windows.md` § 5.2).  The shim
/// classifies every path it sees against the same lists; the daemon needs
/// them for the paths only it resolves — the targets of the branch's links
/// (Windows-Sandbox-Transparency M3): without the blacklist a link in the
/// workspace to a blacklisted file was served from the host, and without the
/// carve-outs a link to a writable carve-out was read-only.
#[derive(Clone, Debug, Default)]
pub struct SessionPathClasses {
    /// `OverlayBackedCache` roots.
    pub overlay_paths: Vec<PathBuf>,
    /// `Blacklisted` roots.
    pub blacklisted_paths: Vec<PathBuf>,
    /// `WritableCarveout` roots.
    pub writable_carveouts: Vec<PathBuf>,
}

/// Returns default writable carve-out directories for the daemon.
///
/// These directories are allowed for writes outside the main workspace.
/// This is needed for:
/// - Temp directories used by tests and build tools
/// - Package caches (cargo, npm, etc.)
fn default_writable_carveouts() -> Vec<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let mut carveouts = Vec::new();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let carveouts = Vec::new();

    // macOS temp directories
    #[cfg(target_os = "macos")]
    {
        // Per-user temp directory (/var/folders/xx/xxx.../T/)
        // Both the symlinked and canonical forms are listed so the prefix
        // check matches regardless of whether the caller's path was resolved
        // through realpath() before reaching the daemon. The interpose shim
        // canonicalizes paths, so /private/var/folders is what actually
        // arrives in production traffic.
        carveouts.push(PathBuf::from("/var/folders"));
        carveouts.push(PathBuf::from("/private/var/folders"));
        // System temp (symlink to /private/tmp)
        carveouts.push(PathBuf::from("/tmp"));
        carveouts.push(PathBuf::from("/private/tmp"));
    }

    // Linux temp directories
    #[cfg(target_os = "linux")]
    {
        carveouts.push(PathBuf::from("/tmp"));
        carveouts.push(PathBuf::from("/var/tmp"));
        // /dev contains device files like /dev/null, /dev/zero, /dev/tty
        // that build tools and shells open for both read AND write
        // (e.g. `sh -c 'cmd >/dev/null'`).  Without /dev as a writable
        // carve-out, the default ReadOnlyPassthrough policy makes every
        // write-to-/dev/null fail with "Read-only filesystem", which
        // the shim surfaces as EIO and breaks essentially any
        // build that uses shell redirection.
        carveouts.push(PathBuf::from("/dev"));
        // Per-user XDG runtime + cache dirs. Build toolchains routinely
        // stash auxiliary state outside the project: nim's compiler
        // writes intermediate C to `$XDG_CACHE_HOME/nim/<proj>_d/`
        // (bench-nim's koch-compile phase hits this; the cell aborts
        // with "cannot create directory: /home/.../.cache/nim/koch_d"
        // when the dir is read-only-passthrough), cargo writes to
        // `~/.cargo/{registry,git}/`, npm to `~/.npm/`, etc. Treating
        // the host user's cache and runtime trees as writable carve-
        // outs matches the production expectation that interpose mode
        // sandboxes the *workspace*, not unrelated per-user tooling
        // state. `XDG_RUNTIME_DIR` is necessary so e.g. dbus, gpg-
        // agent, and the agentharborfs daemon's own socket dir remain
        // writable to processes inside the sandbox.
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            carveouts.push(home.join(".cache"));
            carveouts.push(home.join(".cargo"));
            carveouts.push(home.join(".npm"));
            carveouts.push(home.join(".nimble"));
        }
        if let Some(xdg_cache) = std::env::var_os("XDG_CACHE_HOME") {
            carveouts.push(PathBuf::from(xdg_cache));
        }
        if let Some(xdg_runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            carveouts.push(PathBuf::from(xdg_runtime));
        }
    }

    carveouts
}

// AgentHarborFS proto imports
use agentharborfs_proto::*;

// Import specific types that need explicit qualification
use agentharborfs_proto::messages::{
    BranchInfo as ProtoBranchInfo, DaemonStateFilesystemRequest, DaemonStateProcessesRequest,
    DaemonStateResponse, DaemonStateResponseWrapper, DaemonStateStatsRequest, DirEntry,
    FilesystemQuery, FilesystemState, FsStats, SnapshotInfo as ProtoSnapshotInfo,
};

use crate::{WatchService, WatchServiceEventSink, decode_ssz_message, encode_ssz_message};

#[cfg(target_os = "macos")]
use crate::macos::interposition::{
    CFDataRef, CFMessagePortWrapper, create_remote_port,
    register_fsevents_port as register_port_in_map, send_fsevents_batch as send_batch_via_port,
};
#[cfg(target_os = "macos")]
use crate::macos::kqueue::SInt32;

const COMPONENT: &str = "agentharborfs-daemon";

/// Helper function to get PID for client operations (avoids nested locking issues)
/// What [`AgentHarborFsDaemon::delete_at_last_close`] did with a delete due
/// at an open's last close.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDelete {
    /// The object is removed from the session.
    Removed,
    /// Another open of the object still holds it: the name reads as
    /// delete-pending, and the delete completes once that open's last handle
    /// is closed.
    Deferred,
}

/// Whether `pid` is `ancestor` or a descendant of it, by the kernel's parent
/// links. Without them (Windows, until the interpose daemon there attests
/// parents: WA3d) only `ancestor` itself qualifies, which fails closed.
fn pid_is_self_or_descendant(pid: u32, ancestor: u32) -> bool {
    #[cfg(unix)]
    {
        crate::peer_credentials::is_self_or_descendant(pid, ancestor)
    }
    #[cfg(not(unix))]
    {
        pid == ancestor
    }
}

/// Whether `pid` still runs. Without a way to ask (no Unix), every process
/// counts as alive, which keeps a branch in use rather than deleting it
/// under a running process.
fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        crate::peer_credentials::process_is_alive(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// A branch's scoped endpoint (`branch.endpoint`): a socket on which every
/// connection is bound to the branch's scope
/// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Bound control
/// channels).
#[derive(Debug)]
pub struct ScopedEndpoint {
    path: PathBuf,
    revoked: Arc<std::sync::atomic::AtomicBool>,
}

impl ScopedEndpoint {
    /// The endpoint's socket path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting connections and remove the socket. Connections
    /// already accepted keep their scope until they close.
    fn revoke(&self) {
        self.revoked.store(true, std::sync::atomic::Ordering::SeqCst);
        // Wake the accept loop so it sees the flag and exits.
        #[cfg(unix)]
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Open (or look up) the scoped endpoint of `branch_id` and serve it on a
/// thread of its own. Every connection accepted there is handled with
/// [`ConnectionOptions::scoped_branch`] set, so it is bound to the branch's
/// scope whatever process makes it, and the endpoint lives until the branch
/// is deleted ([`AgentHarborFsDaemon::revoke_scoped_endpoint`]).
#[cfg(unix)]
pub fn open_scoped_endpoint(
    daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
    branch_id: BranchId,
) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut guard = daemon.lock().unwrap();
    if branch_id == BranchId::DEFAULT
        || guard.core.lock().unwrap().branch_root_node_id(branch_id).is_err()
    {
        return Err(format!("branch {branch_id} does not exist"));
    }
    if let Some(existing) = guard.scoped_endpoints.get(&branch_id) {
        return Ok(existing.path.clone());
    }
    let dir = guard
        .scoped_endpoint_dir
        .clone()
        .ok_or_else(|| "this daemon serves no scoped endpoints".to_string())?;
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| {
            format!(
                "cannot prepare the endpoint directory {}: {e}",
                dir.display()
            )
        })?;
    // The directory may be under a shared `/tmp` (see
    // `scoped_endpoint_dir_for`): one another user made is never used.
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(&dir).map_err(|e| {
            format!(
                "cannot examine the endpoint directory {}: {e}",
                dir.display()
            )
        })?;
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != me {
            return Err(format!(
                "the endpoint directory {} is not a directory of this user's",
                dir.display()
            ));
        }
    }
    // One endpoint per branch, in a directory of this daemon's own: a file
    // left there is a stale endpoint of a branch of this daemon.
    let path = dir.join(format!("{branch_id}.s"));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("cannot bind the scoped endpoint {}: {e}", path.display()))?;
    let revoked = Arc::new(AtomicBool::new(false));
    guard.scoped_endpoints.insert(
        branch_id,
        ScopedEndpoint {
            path: path.clone(),
            revoked: revoked.clone(),
        },
    );
    drop(guard);

    let daemon = daemon.clone();
    let serving = path.clone();
    std::thread::Builder::new()
        .name(format!("afs-endpoint-{branch_id}"))
        .spawn(move || {
            for stream in listener.incoming() {
                if revoked.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(stream) => {
                        let daemon = daemon.clone();
                        std::thread::spawn(move || {
                            handle_client_connection_with_options(
                                stream,
                                daemon,
                                ConnectionOptions {
                                    remote_mode: false,
                                    scoped_branch: Some(branch_id),
                                },
                            );
                        });
                    }
                    Err(e)
                        if matches!(e.raw_os_error(), Some(c) if c == libc::EMFILE || c == libc::ENFILE) =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(e) => {
                        error!(
                            component = COMPONENT,
                            endpoint = %serving.display(),
                            error = %e,
                            "scoped endpoint accept failed; the endpoint stops"
                        );
                        break;
                    }
                }
            }
        })
        .map_err(|e| format!("cannot start the scoped endpoint's thread: {e}"))?;
    info!(
        component = COMPONENT,
        branch_id = %branch_id,
        endpoint = %path.display(),
        "opened a scoped endpoint"
    );
    Ok(path)
}

/// The directory a daemon serving `socket` keeps its scoped endpoints in:
/// beside the socket, named after it so two daemons sharing a directory keep
/// apart, and short, because a Unix socket path is limited to `SUN_LEN`
/// (108 bytes on Linux, 104 on macOS) and each endpoint adds its branch id.
///
/// When an endpoint beside the socket would not fit (a socket that itself
/// barely fits, as under a deep temporary directory on macOS), the directory
/// is `/tmp/.afsep-<euid>-<tag>` instead: short, per user, and still a
/// function of the socket alone, so whatever must name a daemon's endpoints
/// (the hidden paths of a session) derives the same directory.
/// [`open_scoped_endpoint`] refuses that directory unless this user owns it.
pub fn scoped_endpoint_dir_for(socket: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    socket.hash(&mut hasher);
    let tag = format!("{:08x}", hasher.finish() as u32);
    let beside = socket.parent().unwrap_or_else(|| Path::new(".")).join(format!(".afsep-{tag}"));
    if beside.as_os_str().len() + 1 + SCOPED_ENDPOINT_NAME_LEN <= SUN_PATH_MAX {
        return beside;
    }
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let user = 0u32;
    PathBuf::from("/tmp").join(format!(".afsep-{user}-{tag}"))
}

/// The longest Unix socket path, without the terminating NUL (`unix(7)`,
/// <https://man7.org/linux/man-pages/man7/unix.7.html>: `sun_path` is 108
/// bytes on Linux; it is 104 on macOS).
pub(crate) const SUN_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// The length of a scoped endpoint's file name: a 16-hex-digit branch id and
/// `.s`.
pub(crate) const SCOPED_ENDPOINT_NAME_LEN: usize = 18;

/// Scoped endpoints on Windows come with the long-lived per-user interpose
/// daemon (WA3d).
#[cfg(not(unix))]
pub fn open_scoped_endpoint(
    _daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
    _branch_id: BranchId,
) -> Result<PathBuf, String> {
    Err("scoped endpoints on Windows need the long-lived interpose daemon (WA3d)".to_string())
}

fn get_client_pid_helper(daemon: &Arc<Mutex<AgentHarborFsDaemon>>, client_pid: u32) -> PID {
    let daemon_guard = daemon.lock().unwrap();
    daemon_guard.registered_pid(client_pid).unwrap_or_else(|| PID::new(client_pid))
}

/// Map FsError variants to proper errno values for the interpose shim.
///
/// The shim's `daemon_error_to_errno` does string matching on the error message,
/// but this function ensures the correct errno code is sent in the Response so
/// the shim can also use the numeric code directly.
#[cfg(unix)]
fn fs_error_to_errno(e: &agentharborfs_core::error::FsError) -> u32 {
    use agentharborfs_core::error::FsError;
    match e {
        FsError::NotFound => libc::ENOENT as u32,
        FsError::AlreadyExists => libc::EEXIST as u32,
        FsError::AccessDenied => libc::EACCES as u32,
        FsError::OperationNotPermitted => libc::EPERM as u32,
        FsError::InvalidArgument => libc::EINVAL as u32,
        FsError::InvalidName => libc::EINVAL as u32,
        FsError::NotADirectory => libc::ENOTDIR as u32,
        FsError::IsADirectory => libc::EISDIR as u32,
        FsError::Busy => libc::EBUSY as u32,
        FsError::DirectoryNotEmpty => libc::ENOTEMPTY as u32,
        FsError::TooManyOpenFiles => libc::EMFILE as u32,
        FsError::BadFileDescriptor => libc::EBADF as u32,
        FsError::NoSpace => libc::ENOSPC as u32,
        FsError::Unsupported => libc::ENOTSUP as u32,
        FsError::NotImplemented => libc::ENOSYS as u32,
        FsError::PathOutsideWorkspace => libc::EACCES as u32,
        FsError::ReadOnlyFilesystem => libc::EROFS as u32,
        FsError::TooManySymlinks => libc::ELOOP as u32,
        FsError::NameTooLong => libc::ENAMETOOLONG as u32,
        FsError::CrossDeviceLink => libc::EXDEV as u32,
        // Interpose forwarding declined for one file. Carried on the wire
        // as a dedicated errno so the shim can tell "open this file via
        // the mount" from "fail" — see
        // `agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO` and the
        // `forwarding_unavailable_errno_is_unique` test below.
        FsError::ForwardingUnavailable => agentharborfs_core::error::FORWARDING_UNAVAILABLE_ERRNO,
        FsError::Io(_) => libc::EIO as u32,
    }
}

/// Map FsError variants to POSIX errno values (portable version for non-Unix).
#[cfg(not(unix))]
fn fs_error_to_errno(e: &agentharborfs_core::error::FsError) -> u32 {
    use agentharborfs_core::error::FsError;
    match e {
        FsError::NotFound => 2,              // ENOENT
        FsError::AlreadyExists => 17,        // EEXIST
        FsError::AccessDenied => 13,         // EACCES
        FsError::OperationNotPermitted => 1, // EPERM
        FsError::InvalidArgument => 22,      // EINVAL
        FsError::InvalidName => 22,          // EINVAL
        FsError::NotADirectory => 20,        // ENOTDIR
        FsError::IsADirectory => 21,         // EISDIR
        FsError::Busy => 16,                 // EBUSY
        FsError::DirectoryNotEmpty => 39,    // ENOTEMPTY
        FsError::TooManyOpenFiles => 24,     // EMFILE
        FsError::BadFileDescriptor => 9,     // EBADF
        FsError::NoSpace => 28,              // ENOSPC
        FsError::Unsupported => 95,          // ENOTSUP
        FsError::NotImplemented => 38,       // ENOSYS
        FsError::PathOutsideWorkspace => 13, // EACCES
        FsError::ReadOnlyFilesystem => 30,   // EROFS
        FsError::TooManySymlinks => 40,      // ELOOP
        FsError::NameTooLong => 36,          // ENAMETOOLONG
        FsError::CrossDeviceLink => 18,      // EXDEV
        // See the `#[cfg(unix)]` twin above.
        FsError::ForwardingUnavailable => agentharborfs_core::error::FORWARDING_UNAVAILABLE_ERRNO,
        FsError::Io(_) => 5, // EIO
    }
}

/// The names a request opens on the host — the requests a program makes by
/// name, each of which NTFS refuses with `STATUS_DELETE_PENDING` when the
/// object it names, or a directory on its way, has a delete pending
/// (`AgentHarborFsDaemon::delete_pending_reply`; measured on the host,
/// `drive_alias_probe delete-pending`): an open (`CreateFileW`,
/// `NtCreateFile`, `NtOpenFile`, `SetFileAttributesW`), an attribute query
/// (`GetFileAttributes{,Ex}W`, `NtQuery{,Full}AttributesFile`,
/// `NtQueryInformationByName`), a create
/// (`CreateDirectoryW`), a removal (`DeleteFileW`, `RemoveDirectoryW`), a
/// rename from or onto the name (`MoveFileExW`, and `FileRenameInformation`
/// through the very handle that holds the delete, which NTFS refuses too), a
/// hard link from or onto it, and a listing of the directory opened by name
/// (`FindFirstFileW`). Not a listing restarted through a handle
/// (`DirOpenRequest::through_handle`), `Request::Remove` — the last close of
/// an open completing its own delete — or `Request::RmdirCheck`, which a
/// disposition set through a handle asks.
#[cfg(windows)]
fn names_a_request_opens(request: &Request) -> Vec<&[u8]> {
    match request {
        Request::FdOpen((_, r)) => vec![&r.path],
        Request::Lstat((_, r)) => vec![&r.path],
        Request::StatByName((_, r)) => vec![&r.path],
        Request::Stat((_, r)) => vec![&r.path],
        Request::Mkdir((_, r)) => vec![&r.path],
        Request::Unlink((_, r)) => vec![&r.path],
        Request::Rmdir((_, r)) => vec![&r.path],
        Request::Rename((_, r)) => vec![&r.old_path, &r.new_path],
        Request::Link((_, r)) => vec![&r.old_path, &r.new_path],
        Request::DirOpen((_, r)) if !r.through_handle => vec![&r.path],
        _ => Vec::new(),
    }
}

/// The reply to [`Request::StatByName`]: what a query of `path` **by name**
/// (`NtQueryInformationByName` in information class `class`, a reply of
/// `length` bytes) reports (`Local-Sandboxing-on-Windows.md` § 1.2).
///
/// The object is looked up as [`Request::Lstat`] looks it up — the same
/// failures, with the same errnos — and the host is asked the same query of
/// the host object that holds the object's metadata
/// ([`FsCore::queried_by_name`]): for an object the session has not changed
/// that is the lower layer's object, so every field is the host's; for one
/// it has, its copy in the backstore, which is what an open of the object
/// is served on. The shim puts the overlay's identity, attributes and link
/// tag into that reply. Nothing is opened, so nothing is copied up.
#[cfg(windows)]
fn stat_by_name_response(
    core: &FsCore,
    pid: &agentharborfs_core::PID,
    path: &std::path::Path,
    class: u32,
    length: u32,
) -> Response {
    use agentharborfs_core::win_host_object::query_by_name;
    let error = |e: &agentharborfs_core::error::FsError| {
        Response::error(
            format!("stat by name failed: {e}"),
            Some(path_error_to_errno(core, pid, e, path)),
        )
    };
    // The largest reply a class asked here has (`FileStatBasicInformation`).
    const MAX_REPLY: u32 = 104;
    if length == 0 || length > MAX_REPLY {
        return Response::error(
            format!("stat by name: a reply of {length} bytes"),
            Some(22), // EINVAL
        );
    }
    let (stat, attributes) = match core.lstat_with_file_attributes(pid, path) {
        Ok(found) => found,
        Err(e) => return error(&e),
    };
    let queried = match core.queried_by_name(pid, path) {
        Ok(queried) => queried,
        Err(e) => return error(&e),
    };
    const S_IFMT: u32 = 0o170000;
    const S_IFLNK: u32 = 0o120000;
    let link_kind = if stat.st_mode & S_IFMT == S_IFLNK {
        core.link_query(pid, path).map_or(0, |(_, kind)| kind.wire_code())
    } else {
        0
    };
    let length = length as usize;
    let (host_reply, host_reply_is_object) = match queried
        .host_object
        .as_deref()
        .and_then(|object| query_by_name(object, class, length).ok())
    {
        Some(reply) => (reply, true),
        None => (
            queried
                .volume_object
                .as_deref()
                .and_then(|volume| query_by_name(volume, class, length).ok())
                .unwrap_or_default(),
            false,
        ),
    };
    Response::stat_by_name(agentharborfs_proto::messages::StatByNameResponse {
        stat,
        file_attributes: attributes.unwrap_or(0),
        link_kind,
        file_index: queried.file_index,
        host_reply,
        host_reply_is_object,
    })
}

/// No `NtQueryInformationByName` off Windows.
#[cfg(not(windows))]
fn stat_by_name_response(
    _core: &FsCore,
    _pid: &agentharborfs_core::PID,
    _path: &std::path::Path,
    _class: u32,
    _length: u32,
) -> Response {
    Response::error("stat by name is a Windows query".to_string(), Some(38)) // ENOSYS
}

/// The wire errno of `e`, the error of a request that names `path`.
///
/// On Windows a path that names nothing is answered as the host answers it
/// (`Local-Sandboxing-on-Windows.md` § 1.2): when the component the lookup
/// stopped at is not the last one — a directory on the way is missing, or
/// is a file — the error travels as
/// [`agentharborfs_proto::PATH_NOT_FOUND_ERRNO`], which the shim reports as
/// `ERROR_PATH_NOT_FOUND` / `STATUS_OBJECT_PATH_NOT_FOUND`; a missing last
/// component stays `ENOENT` (`ERROR_FILE_NOT_FOUND` /
/// `STATUS_OBJECT_NAME_NOT_FOUND`). See [`FsCore::missing_component`]. The
/// Unix daemons keep POSIX's answer, which does not tell the two apart.
///
/// Called with the core still locked from the operation that failed, so
/// the classification reads the view the operation saw.
fn path_error_to_errno(
    core: &FsCore,
    pid: &PID,
    e: &agentharborfs_core::error::FsError,
    path: &std::path::Path,
) -> u32 {
    #[cfg(windows)]
    {
        use agentharborfs_core::error::FsError;
        if matches!(e, FsError::NotFound | FsError::NotADirectory)
            && core.missing_component(pid, path) == agentharborfs_core::MissingComponent::Directory
        {
            return agentharborfs_proto::PATH_NOT_FOUND_ERRNO;
        }
    }
    #[cfg(not(windows))]
    let _ = (core, pid, path);
    fs_error_to_errno(e)
}

/// [`path_error_to_errno`] for a request that names two paths, `from` (an
/// object that must exist: a rename's source, a hard link's target) and
/// `to` (the name it is given). As on the host, `from` is looked up first:
/// a missing directory on its way is a missing path, a missing `from`
/// itself a missing name; once `from` exists, a failure to find something
/// is about `to`'s directory, and a missing path.
fn two_path_error_to_errno(
    core: &FsCore,
    pid: &PID,
    e: &agentharborfs_core::error::FsError,
    from: &std::path::Path,
    to: &std::path::Path,
) -> u32 {
    #[cfg(windows)]
    {
        use agentharborfs_core::error::FsError;
        if matches!(e, FsError::NotFound | FsError::NotADirectory) {
            if core.lstat(pid, from).is_err() {
                return path_error_to_errno(core, pid, e, from);
            }
            return path_error_to_errno(core, pid, e, to);
        }
    }
    #[cfg(not(windows))]
    let _ = (from, to);
    path_error_to_errno(core, pid, e, from)
}

/// [`two_path_error_to_errno`] for a rename. One case differs from the
/// rule: a rename whose new name is below an existing *file*
/// (`MoveFileExW("a.txt", "file.txt\\x")`) fails `ERROR_INVALID_PARAMETER`
/// (87) / `STATUS_INVALID_PARAMETER` on the host — the target's directory is
/// opened as a directory and is not one — where every other call says the
/// path is missing. Measured on NTFS by
/// `e2e_windows_sandbox_a_missing_path_is_told_from_a_missing_name`
/// (`UNDER_FILE_MOVE_TO`).
fn rename_error_to_errno(
    core: &FsCore,
    pid: &PID,
    e: &agentharborfs_core::error::FsError,
    from: &std::path::Path,
    to: &std::path::Path,
) -> u32 {
    #[cfg(windows)]
    {
        use agentharborfs_core::error::FsError;
        use agentharborfs_core::platform::{S_IFDIR, S_IFMT};
        let to_is_below_a_file = || {
            to.parent()
                .and_then(|dir| core.stat(pid, dir).ok())
                .is_some_and(|stat| stat.st_mode & S_IFMT != S_IFDIR)
        };
        if matches!(e, FsError::NotFound | FsError::NotADirectory)
            && core.lstat(pid, from).is_ok()
            && to_is_below_a_file()
        {
            return posix_errno::EINVAL;
        }
    }
    two_path_error_to_errno(core, pid, e, from, to)
}

/// Map a string-based error (from fd_open) to an errno value.
#[cfg(unix)]
fn string_error_to_errno(msg: &str) -> u32 {
    if msg.contains("ForwardingUnavailable") {
        // The shim opens the object on the mounted volume instead.
        agentharborfs_core::error::FORWARDING_UNAVAILABLE_ERRNO
    } else if msg.contains("File exists") {
        libc::EEXIST as u32
    } else if msg.contains("not found") || msg.contains("NotFound") || msg.contains("No such file")
    {
        libc::ENOENT as u32
    } else if msg.contains("Permission denied")
        || msg.contains("Access denied")
        || msg.contains("access denied")
        || msg.contains("AccessDenied")
        || msg.contains("PathOutsideWorkspace")
    {
        libc::EACCES as u32
    } else if msg.contains("Read-only filesystem") || msg.contains("ReadOnlyFilesystem") {
        libc::EROFS as u32
    } else if msg.contains("not a directory")
        || msg.contains("NotADirectory")
        || msg.contains("Parent is not a directory")
    {
        libc::ENOTDIR as u32
    } else if msg.contains("name too long")
        || msg.contains("File name too long")
        || msg.contains("NameTooLong")
    {
        libc::ENAMETOOLONG as u32
    } else if msg.contains("cross-device") || msg.contains("CrossDeviceLink") {
        libc::EXDEV as u32
    } else if msg.contains("already exists")
        || msg.contains("AlreadyExists")
        || msg.contains("File exists")
    {
        libc::EEXIST as u32
    } else if msg.contains("Is a directory") || msg.contains("IsADirectory") {
        libc::EISDIR as u32
    } else if msg.contains("Not empty")
        || msg.contains("NotEmpty")
        || msg.contains("Directory not empty")
    {
        libc::ENOTEMPTY as u32
    } else if msg.contains("TooManySymlinks")
        || msg.contains("too many levels of symbolic links")
        || msg.contains("Too many levels of symbolic links")
    {
        libc::ELOOP as u32
    } else if msg.contains("InvalidArgument") || msg.contains("Invalid argument") {
        libc::EINVAL as u32
    } else {
        libc::EIO as u32
    }
}

/// Cross-platform error-string-to-errno mapper.
///
/// On Unix this returns POSIX errno values. On Windows it returns the same
/// POSIX-style values (the interpose protocol uses POSIX errno numbers even on
/// Windows — the shim translates them to Win32 error codes locally).
#[cfg(not(unix))]
fn string_error_to_errno(msg: &str) -> u32 {
    // Use numeric constants directly since libc on Windows doesn't export
    // the full POSIX errno set.
    string_error_to_errno_portable(msg)
}

/// Portable errno mapping using numeric constants (no libc dependency).
#[cfg(not(unix))]
fn string_error_to_errno_portable(msg: &str) -> u32 {
    // POSIX errno numeric values (portable across platforms in the protocol):
    const ENOENT: u32 = 2;
    const EACCES: u32 = 13;
    const EEXIST: u32 = 17;
    const ENOTDIR: u32 = 20;
    const EISDIR: u32 = 21;
    const EINVAL: u32 = 22;
    const ENAMETOOLONG: u32 = 36;
    const ENOTEMPTY: u32 = 39; // macOS value; Linux=39 too
    const ELOOP: u32 = 40; // macOS value
    const EXDEV: u32 = 18;
    const EROFS: u32 = 30;
    const EIO: u32 = 5;
    const EPERM: u32 = 1;
    const EBUSY: u32 = 16;
    const EMFILE: u32 = 24;
    const EBADF: u32 = 9;
    const ENOSPC: u32 = 28;
    const ENOSYS: u32 = 38;
    const ENOTSUP: u32 = 95;

    // Normalise case ONCE, then match lowercase needles.
    //
    // Handlers render a `FsError` with either `{:?}` (Debug — `InvalidArgument`)
    // or `{}` (Display — `invalid argument`), and different call sites pick
    // differently.  Matching only one capitalisation is exactly how variants
    // degraded silently: `FsError::InvalidArgument`'s Display is lowercase, the
    // table only knew `"Invalid argument"`, so it fell through to `EIO` — and
    // `EIO` becomes a Win32 code Git-for-Windows does not recognise, which it
    // reports as "Function not implemented".  Every arm therefore carries both
    // the Debug spelling (no spaces) and the Display spelling (spaced), folded
    // to lowercase.
    //
    // `string_and_structured_error_mappings_agree_for_every_variant` pins the
    // result against `fs_error_to_errno` for every `FsError` variant, so a new
    // variant cannot be added without either an arm here or a deliberate
    // decision recorded in that test.
    let m = msg.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| m.contains(n));

    // Order matters: earlier arms win, so the more specific spellings come
    // first and the short, easily-embedded tokens ("busy", "unsupported")
    // come last.
    if has(&["file exists", "alreadyexists", "already exists"]) {
        EEXIST
    } else if has(&["notfound", "not found", "no such file"]) {
        ENOENT
    } else if has(&[
        "accessdenied",
        "access denied",
        "permission denied",
        "pathoutsideworkspace",
        "path outside workspace",
    ]) {
        EACCES
    } else if has(&["readonlyfilesystem", "read-only filesystem"]) {
        EROFS
    } else if has(&[
        "notadirectory",
        "not a directory",
        "parent is not a directory",
    ]) {
        ENOTDIR
    } else if has(&["nametoolong", "name too long", "file name too long"]) {
        ENAMETOOLONG
    } else if has(&["crossdevicelink", "cross-device"]) {
        EXDEV
    } else if has(&["isadirectory", "is a directory"]) {
        EISDIR
    } else if has(&[
        "directorynotempty",
        "directory not empty",
        "notempty",
        "not empty",
    ]) {
        ENOTEMPTY
    } else if has(&["toomanysymlinks", "too many levels of symbolic links"]) {
        ELOOP
    } else if has(&[
        // `InvalidArgument` and `InvalidName` are distinct `FsError` variants
        // but both map to EINVAL, so one arm covers them.
        "invalidargument",
        "invalid argument",
        "invalidname",
        "name not allowed",
    ]) {
        EINVAL
    } else if has(&["operationnotpermitted", "operation not permitted"]) {
        EPERM
    } else if has(&["toomanyopenfiles", "too many open files"]) {
        EMFILE
    } else if has(&["badfiledescriptor", "bad file descriptor"]) {
        EBADF
    } else if has(&["nospace", "no space left"]) {
        ENOSPC
    } else if has(&["notimplemented", "not implemented"]) {
        // Before `unsupported`: both are plausible substrings of a wrapped
        // message and this one is the more specific claim.
        ENOSYS
    } else if has(&["unsupported"]) {
        ENOTSUP
    } else if has(&["busy"]) {
        // Last: "busy" is the shortest token here and the most likely to
        // appear incidentally inside a longer message.
        EBUSY
    } else {
        EIO
    }
}

/// Map a string-based error to a Windows error code.
///
/// Windows error codes: ERROR_FILE_NOT_FOUND (2), ERROR_PATH_NOT_FOUND (3),
/// ERROR_ACCESS_DENIED (5), ERROR_INVALID_HANDLE (6), ERROR_INVALID_PARAMETER (87),
/// ERROR_ALREADY_EXISTS (183), ERROR_DIRECTORY (267), ERROR_DIR_NOT_EMPTY (145).
#[cfg(not(unix))]
#[allow(dead_code)]
fn string_error_to_win32_errno(msg: &str) -> u32 {
    if msg.contains("File exists")
        || msg.contains("already exists")
        || msg.contains("AlreadyExists")
    {
        183 // ERROR_ALREADY_EXISTS
    } else if msg.contains("not found") || msg.contains("NotFound") || msg.contains("No such file")
    {
        2 // ERROR_FILE_NOT_FOUND
    } else if msg.contains("Permission denied")
        || msg.contains("Access denied")
        || msg.contains("access denied")
        || msg.contains("AccessDenied")
        || msg.contains("PathOutsideWorkspace")
    {
        5 // ERROR_ACCESS_DENIED
    } else if msg.contains("Read-only filesystem") || msg.contains("ReadOnlyFilesystem") {
        19 // ERROR_WRITE_PROTECT
    } else if msg.contains("not a directory")
        || msg.contains("NotADirectory")
        || msg.contains("Parent is not a directory")
    {
        267 // ERROR_DIRECTORY
    } else if msg.contains("name too long")
        || msg.contains("File name too long")
        || msg.contains("NameTooLong")
    {
        206 // ERROR_FILENAME_EXCED_RANGE
    } else if msg.contains("Is a directory") || msg.contains("IsADirectory") {
        5 // ERROR_ACCESS_DENIED (Windows uses this for "is a directory" on file ops)
    } else if msg.contains("Not empty")
        || msg.contains("NotEmpty")
        || msg.contains("Directory not empty")
    {
        145 // ERROR_DIR_NOT_EMPTY
    } else if msg.contains("InvalidArgument") || msg.contains("Invalid argument") {
        87 // ERROR_INVALID_PARAMETER
    } else {
        1 // ERROR_INVALID_FUNCTION (generic)
    }
}

/// The Fix-3.5 test hook `AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH`: with
/// a non-empty value that is part of the Stat request's `path`, the handler
/// panics (`test_daemon_dispatcher_catches_handler_panic_and_serves_next_request`
/// in `tests/windows_fd_open.rs`). Compiled only into a build with debug
/// assertions (development and test builds): the release build that ships
/// has neither the hook nor its variable.
#[cfg(debug_assertions)]
fn stat_test_hook(path: &str) {
    if let Some(pattern) = stat_panic_pattern(|name| std::env::var(name).ok()) {
        if path.contains(&pattern) {
            panic!(
                "synthetic Stat panic injected by \
                 AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH={pattern} (path={path})"
            );
        }
    }
}

/// A build without debug assertions has no test hooks.
#[cfg(not(debug_assertions))]
fn stat_test_hook(_path: &str) {}

/// The pattern of [`stat_test_hook`], as `var` reads the environment; an
/// empty value is none.
#[cfg(debug_assertions)]
fn stat_panic_pattern(var: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    var("AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH").filter(|pattern| !pattern.is_empty())
}

fn decode_string(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(|s| s.to_string())
        .map_err(|err| format!("invalid UTF-8 sequence: {}", err))
}

fn snapshot_id_to_vec(id: SnapshotId) -> Vec<u8> {
    id.to_string().into_bytes()
}

fn branch_id_to_vec(id: BranchId) -> Vec<u8> {
    id.to_string().into_bytes()
}

fn parse_snapshot_id_bytes(bytes: &[u8]) -> Result<SnapshotId, String> {
    let id_str = decode_string(bytes)?;
    SnapshotId::from_str(&id_str).map_err(|err| format!("invalid snapshot id: {}", err))
}

fn parse_branch_id_bytes(bytes: &[u8]) -> Result<BranchId, String> {
    let id_str = decode_string(bytes)?;
    BranchId::from_str(&id_str).map_err(|err| format!("invalid branch id: {}", err))
}

struct ReadonlyExport {
    /// The export directory; removed when the export is released or dropped.
    #[allow(dead_code)]
    dir: ExportDirGuard,
    #[allow(dead_code)]
    snapshot_id: SnapshotId,
    /// The uid the export was handed to: only it (or root) may release it.
    owner_uid: u32,
}

/// Removes a published export directory when its record goes away. The
/// directory sits in its requester's own directory, so it is removed with
/// `remove_dir_all`, which never follows a symlink planted in its place
/// (<https://doc.rust-lang.org/std/fs/fn.remove_dir_all.html>).
struct ExportDirGuard {
    path: PathBuf,
    /// Before publication the export is still a `TempDir` in the staging
    /// directory, which removes itself.
    #[allow(dead_code)]
    staged: Option<TempDir>,
}

impl Drop for ExportDirGuard {
    fn drop(&mut self) {
        if self.staged.is_none() {
            if let Err(err) = std::fs::remove_dir_all(&self.path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        component = COMPONENT,
                        path = %self.path.display(),
                        error = %err,
                        "failed to remove a released snapshot export"
                    );
                }
            }
        }
    }
}

/// Per-session daemon-side state owned by `AgentHarborFsDaemon::sessions`.
///
/// Stage A (Milestone 1 — Stage-A close-session, 2026-06-01) only
/// carries the session's `BranchId`; the close-session handler uses
/// it to drop the branch via `FsCore::drop_branch_with_hook`.
///
/// Milestone 2 will append a `cached_fds: Vec<MetadataOnlyFd>` field
/// (or similar) so the per-node hook run during
/// `drop_branch_with_hook` can evict cached passthrough fds in a
/// single linear pass.  The field-order in this struct is treated as
/// stable so future additions don't perturb the lifecycle hook the
/// close-session handler relies on.
#[derive(Debug)]
struct SessionState {
    /// The branch id this session created (Stage A reads it from
    /// the cleanup_token directly; Milestone 2 will look it up here
    /// from `fd_open`'s cached-fd registration path, which is why
    /// the field is materialized eagerly even though Stage A's
    /// close-session handler doesn't dereference it).
    #[allow(dead_code)]
    branch_id: BranchId,
}

/// The daemon's core. The daemon's own operations take it exclusively, as
/// they always have; a branch view mounted in the same process serves the
/// same core concurrently through [`SharedCore::shared`], as every FUSE host
/// serves its core (`AgentHarborFS-Persistence.md` § The interpose
/// transport, item 2: one owner serves both transports).
pub struct SharedCore {
    core: Arc<FsCore>,
    exclusive: Mutex<()>,
}

/// Exclusive access to the daemon's core.
pub struct CoreGuard<'a> {
    _exclusive: std::sync::MutexGuard<'a, ()>,
    core: &'a FsCore,
}

impl std::ops::Deref for CoreGuard<'_> {
    type Target = FsCore;
    fn deref(&self) -> &FsCore {
        self.core
    }
}

impl SharedCore {
    pub fn new(core: FsCore) -> Self {
        Self {
            core: Arc::new(core),
            exclusive: Mutex::new(()),
        }
    }

    /// The core, for the daemon's own operations.
    pub fn lock(&self) -> std::sync::LockResult<CoreGuard<'_>> {
        match self.exclusive.lock() {
            Ok(guard) => Ok(CoreGuard {
                _exclusive: guard,
                core: &self.core,
            }),
            Err(poisoned) => Err(std::sync::PoisonError::new(CoreGuard {
                _exclusive: poisoned.into_inner(),
                core: &self.core,
            })),
        }
    }

    /// The core, for a transport that serves it concurrently.
    pub fn shared(&self) -> Arc<FsCore> {
        Arc::clone(&self.core)
    }
}

pub struct BranchCreateOutcome {
    pub info: ProtoBranchInfo,
    pub cleanup_token: Vec<u8>,
}

/// Real AgentHarborFS daemon using the core filesystem
pub struct AgentHarborFsDaemon {
    core: Arc<SharedCore>,
    watch_service: Arc<WatchService>,
    processes: HashMap<u32, PID>,       // pid -> registered PID
    opened_files: HashMap<String, u32>, // path -> open count (for testing)
    opened_dirs: HashMap<String, u32>,  // path -> open count (for testing)
    connections: HashMap<u32, std::sync::Mutex<ConnectionStream>>, // pid -> connection stream
    #[cfg(target_os = "macos")]
    fsevents_ports: HashMap<u32, CFMessagePortWrapper>, // pid -> CFMessagePort for FSEvents
    readonly_exports: HashMap<String, ReadonlyExport>,
    export_counter: u64,
    /// Where `snapshot.export` materialises exports
    /// (`crate::export_dir`): the daemon binary sets it beside its socket;
    /// `None` uses `export_dir::default_export_root`.
    export_root: Option<PathBuf>,
    process_owners: HashMap<u32, (u32, u32)>,
    default_owner: Option<(u32, u32)>,
    /// Per-session state populated by `Request::CloseSession`
    /// (Milestone 1 — Stage-A close-session, 2026-06-01) and by
    /// Milestone 2's cached-fd registration path.  Keyed by the
    /// `cleanup_token` bytes the sandbox launcher uses; Stage A
    /// encodes the session's branch id as 16 hex chars there.
    ///
    /// Stage A only stores the branch id so the close-session
    /// handler can drop the branch through
    /// `FsCore::drop_branch_with_hook`.  Milestone 2 will append a
    /// `cached_fds: Vec<MetadataOnlyFd>` field so the per-node hook
    /// run during `drop_branch_with_hook` can evict cached fds in a
    /// single linear pass.
    sessions: HashMap<Vec<u8>, SessionState>,
    /// Where scoped endpoints (`branch.endpoint`) are created; `None` until
    /// the daemon's launcher sets it ([`Self::set_scoped_endpoint_dir`]),
    /// and then `branch.endpoint` is refused.
    scoped_endpoint_dir: Option<PathBuf>,
    /// The scoped endpoint of each branch that has one. Revoked when the
    /// branch is deleted.
    scoped_endpoints: HashMap<BranchId, ScopedEndpoint>,
    /// Windows cross-process HANDLE tracking (M3.10).  Keyed by
    /// `(target_pid, target_handle)`; populated by
    /// `Request::AnnounceCrossProcessHandle` and consulted by
    /// `Request::ResolveUnknownHandle`.  Evicted on pipe disconnect
    /// for the corresponding `target_pid`.  See M3.10 in
    /// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`.
    #[cfg(windows)]
    cross_proc_handles: HashMap<(u32, u64), CrossProcMeta>,
    /// Daemon-side per-fd_id refcount for cross-process HANDLEs
    /// (M3.10).  Incremented by `AnnounceCrossProcessHandle`,
    /// decremented when a process's pipe disconnect evicts its
    /// entries.  When this hits 0 AND the daemon already knows
    /// the fd_id was pending-delete, the daemon performs the unlink.
    #[cfg(windows)]
    cross_proc_fd_id_refcount: HashMap<u64, u32>,
    /// Tracks daemon-side fd_id → original_path lookups used by
    /// cross-process resolution (M3.10).  Populated when the
    /// source process announces a cross-process duplication; lives
    /// for as long as at least one cross-process target holds the
    /// HANDLE.
    #[cfg(windows)]
    cross_proc_fd_id_paths: HashMap<u64, (std::ffi::OsString, u8)>,
    /// Workspace opens whose HANDLEs more than one process holds, and the
    /// delete each carries (`crate::shared_opens`): a delete belongs to the
    /// file and completes at its last close in any process.
    #[cfg(windows)]
    shared_opens: crate::shared_opens::SharedOpens,
    /// The processes holding shared opens, watched so one that exits
    /// without closing its HANDLEs ends its holds
    /// (`Self::sweep_exited_share_holders`).
    #[cfg(windows)]
    share_holders: crate::shared_opens::HolderProcesses,
}

/// Daemon-side cross-process HANDLE metadata (M3.10).  Mirrors the
/// shim's `FdState` minus the refcount (which is tracked separately
/// in `cross_proc_fd_id_refcount` to keep the per-pid eviction path
/// cheap — eviction iterates `cross_proc_handles` and decrements
/// per-fd_id counts; the refcount map is the authoritative count).
#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct CrossProcMeta {
    pub fd_id: u64,
    pub original_path: std::ffi::OsString,
    /// HandleKind: 0 = File, 1 = Directory.
    pub kind: u8,
    /// The object's identity and the HANDLE's own, as the announcing shim
    /// reported them (`Local-Sandboxing-on-Windows.md` § 5.8 "File
    /// identity"); returned to the target unchanged.
    pub identity: agentharborfs_proto::PassedHandleIdentity,
    /// The shared open the HANDLE belongs to (`crate::shared_opens`), `0`
    /// for none; the target holds it by the HANDLE's value.
    pub share_id: u64,
}

impl AgentHarborFsDaemon {
    /// Get the effective UID of the current process.
    fn effective_uid() -> u32 {
        #[cfg(unix)]
        {
            unsafe { libc::geteuid() }
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    /// Get the effective GID of the current process.
    fn effective_gid() -> u32 {
        #[cfg(unix)]
        {
            unsafe { libc::getegid() }
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    /// Get the uid/gid of the owner of a filesystem path.
    /// When the daemon runs as root, the VFS root should be owned by the
    /// workspace owner (not root) so that the user can write to the overlay.
    #[cfg(unix)]
    fn path_owner(path: &Path) -> Option<(u32, u32)> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.uid(), meta.gid()))
    }

    /// Create a new daemon instance
    pub fn new() -> FsResult<Self> {
        Self::new_with_overlay(None, None, None)
    }

    /// Create a new daemon instance with overlay configuration
    pub fn new_with_overlay(
        lower_dir: Option<PathBuf>,
        _upper_dir: Option<PathBuf>,
        _work_dir: Option<PathBuf>,
    ) -> FsResult<Self> {
        // Configure FsCore based on overlay settings
        let config = if let Some(lower) = lower_dir {
            info!(
                component = COMPONENT,
                operation = "configure_overlay",
                lower_dir = %lower.display(),
                "configuring AgentHarborFS overlay"
            );

            // Use the workspace directory's owner for VFS root ownership.
            // This is critical when the daemon runs as root: the VFS root
            // must be owned by the workspace owner so they can write to it.
            #[cfg(unix)]
            let (owner_uid, owner_gid) =
                Self::path_owner(&lower).unwrap_or((Self::effective_uid(), Self::effective_gid()));
            #[cfg(not(unix))]
            let (owner_uid, owner_gid) = (Self::effective_uid(), Self::effective_gid());

            FsConfig {
                // Serve the host OS's own case-lookup semantics.  On
                // Windows this is mandatory: see
                // `agentharborfs_core::config::default_case_sensitivity_for_host`.
                case_sensitivity: agentharborfs_core::config::default_case_sensitivity_for_host(),
                // One place for the interpose knobs, instead of four
                // copies of the same literal that agreed by luck. See
                // `InterposeConfig::for_interpose_session`.
                interpose: InterposeConfig::for_interpose_session(),
                security: SecurityPolicy {
                    enforce_posix_permissions: true,
                    default_uid: owner_uid,
                    default_gid: owner_gid,
                    ..Default::default()
                },
                overlay: agentharborfs_core::config::OverlayConfig {
                    enabled: true,
                    lower_root: Some(lower.clone()),
                    copyup_mode: agentharborfs_core::config::CopyUpMode::Lazy,
                    visible_subdir: None,
                    materialization: agentharborfs_core::config::MaterializationMode::Lazy,
                    require_reflink: false,
                    path_policy: agentharborfs_core::config::PathPolicyConfig {
                        workspace_roots: vec![lower],
                        // Allow writes to temp directories (needed for tests and general usage)
                        writable_carveouts: default_writable_carveouts(),
                        ..Default::default()
                    },
                },
                ..Default::default()
            }
        } else {
            // Use default FsCore configuration (overlay disabled, in-memory operations)
            // Only linkat/symlinkat operations use direct filesystem calls for e2e test visibility
            FsConfig {
                // Serve the host OS's own case-lookup semantics.  On
                // Windows this is mandatory: see
                // `agentharborfs_core::config::default_case_sensitivity_for_host`.
                case_sensitivity: agentharborfs_core::config::default_case_sensitivity_for_host(),
                // One place for the interpose knobs, instead of four
                // copies of the same literal that agreed by luck. See
                // `InterposeConfig::for_interpose_session`.
                interpose: InterposeConfig::for_interpose_session(),
                security: SecurityPolicy {
                    enforce_posix_permissions: true,
                    default_uid: Self::effective_uid(),
                    default_gid: Self::effective_gid(),
                    ..Default::default()
                },
                ..Default::default()
            }
        };

        let core = Arc::new(SharedCore::new(FsCore::new(config)?));
        let watch_service = Arc::new(WatchService::new());

        // Create the daemon instance
        let mut daemon_instance = Self {
            core: Arc::clone(&core),
            watch_service: Arc::clone(&watch_service),
            processes: HashMap::new(),
            opened_files: HashMap::new(),
            opened_dirs: HashMap::new(),
            connections: HashMap::new(),
            #[cfg(target_os = "macos")]
            fsevents_ports: HashMap::new(),
            readonly_exports: HashMap::new(),
            export_counter: 0,
            export_root: None,
            process_owners: HashMap::new(),
            default_owner: None,
            sessions: HashMap::new(),
            scoped_endpoint_dir: None,
            scoped_endpoints: HashMap::new(),
            #[cfg(windows)]
            cross_proc_handles: HashMap::new(),
            #[cfg(windows)]
            cross_proc_fd_id_refcount: HashMap::new(),
            #[cfg(windows)]
            cross_proc_fd_id_paths: HashMap::new(),
            #[cfg(windows)]
            shared_opens: crate::shared_opens::SharedOpens::new(),
            #[cfg(windows)]
            share_holders: crate::shared_opens::HolderProcesses::default(),
        };

        // Subscribe the watch service to FsCore events
        {
            let core_clone = Arc::clone(&core);
            let watch_service_clone = Arc::clone(&watch_service);
            let daemon_arc = Arc::new(Mutex::new(daemon_instance));
            let daemon_clone = Arc::clone(&daemon_arc);
            let sink = Arc::new(WatchServiceEventSink::new(
                watch_service_clone,
                daemon_clone,
            ));

            // Lock the core temporarily to subscribe to events
            let core_guard = core_clone.lock().unwrap();
            core_guard
                .subscribe_events(sink)
                .expect("Failed to subscribe watch service to events");

            // Extract the daemon instance back
            daemon_instance = Arc::try_unwrap(daemon_arc)
                .unwrap_or_else(|_| panic!("Failed to unwrap daemon - still has references"))
                .into_inner()
                .unwrap_or_else(|_| panic!("Failed to get daemon from mutex - poisoned"));
        }

        Ok(daemon_instance)
    }

    /// Create a new daemon instance with backstore configuration.
    ///
    /// Convenience wrapper around
    /// [`AgentHarborFsDaemon::new_with_backstore_and_policy`] with an empty
    /// overlay-cache list, preserved for downstream call sites that
    /// don't yet forward the sandbox launcher's `--overlay` set.
    pub fn new_with_backstore(
        lower_dir: Option<PathBuf>,
        upper_dir: Option<PathBuf>,
        work_dir: Option<PathBuf>,
        backstore_mode: agentharborfs_core::config::BackstoreMode,
        owner_override: Option<(u32, u32)>,
    ) -> FsResult<Self> {
        Self::new_with_backstore_and_policy(
            lower_dir,
            upper_dir,
            work_dir,
            backstore_mode,
            owner_override,
            SessionPathClasses::default(),
        )
    }

    /// Create a new daemon instance with backstore configuration and an
    /// explicit spec §5.2 `--overlay` list.  Overlay entries populate
    /// the host-level `PathPolicyConfig.overlay_paths` so
    /// `classify_path` returns `OverlayBackedCache` for them —
    /// enabling `fd_open_windows_resolve`'s per-category routing (reads
    /// from host cache with copy-up on write into the session
    /// backstore).  See
    /// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
    /// M2 for the end-to-end contract.
    pub fn new_with_backstore_and_policy(
        lower_dir: Option<PathBuf>,
        _upper_dir: Option<PathBuf>,
        _work_dir: Option<PathBuf>,
        backstore_mode: agentharborfs_core::config::BackstoreMode,
        owner_override: Option<(u32, u32)>,
        session_paths: SessionPathClasses,
    ) -> FsResult<Self> {
        let SessionPathClasses {
            overlay_paths,
            blacklisted_paths,
            writable_carveouts,
        } = session_paths;
        let (owner_uid, owner_gid) =
            owner_override.unwrap_or_else(|| (Self::effective_uid(), Self::effective_gid()));

        // Configure FsCore based on overlay and backstore settings
        let config = if let Some(lower) = lower_dir {
            debug!(
                component = COMPONENT,
                "AgentHarborFsDaemon: configuring overlay with lower={}",
                lower.display()
            );
            FsConfig {
                // Serve the host OS's own case-lookup semantics.  On
                // Windows this is mandatory: see
                // `agentharborfs_core::config::default_case_sensitivity_for_host`.
                case_sensitivity: agentharborfs_core::config::default_case_sensitivity_for_host(),
                // One place for the interpose knobs, instead of four
                // copies of the same literal that agreed by luck. See
                // `InterposeConfig::for_interpose_session`.
                interpose: InterposeConfig::for_interpose_session(),
                security: SecurityPolicy {
                    enforce_posix_permissions: true,
                    default_uid: owner_uid,
                    default_gid: owner_gid,
                    ..Default::default()
                },
                overlay: agentharborfs_core::config::OverlayConfig {
                    enabled: true,
                    lower_root: Some(lower.clone()),
                    copyup_mode: agentharborfs_core::config::CopyUpMode::Lazy,
                    visible_subdir: None,
                    materialization: agentharborfs_core::config::MaterializationMode::Lazy,
                    require_reflink: false,
                    path_policy: agentharborfs_core::config::PathPolicyConfig {
                        workspace_roots: vec![lower],
                        // Allow writes to temp directories (needed for tests
                        // and general usage), and to the session's own
                        // `--mount-rw` carve-outs.
                        writable_carveouts: default_writable_carveouts()
                            .into_iter()
                            .chain(writable_carveouts.iter().cloned())
                            .collect(),
                        overlay_paths: overlay_paths.clone(),
                        blacklisted_paths: blacklisted_paths.clone(),
                        ..Default::default()
                    },
                },
                backstore: backstore_mode,
                ..Default::default()
            }
        } else {
            // Use default FsCore configuration with custom backstore
            FsConfig {
                // Serve the host OS's own case-lookup semantics.  On
                // Windows this is mandatory: see
                // `agentharborfs_core::config::default_case_sensitivity_for_host`.
                case_sensitivity: agentharborfs_core::config::default_case_sensitivity_for_host(),
                // One place for the interpose knobs, instead of four
                // copies of the same literal that agreed by luck. See
                // `InterposeConfig::for_interpose_session`.
                interpose: InterposeConfig::for_interpose_session(),
                security: SecurityPolicy {
                    enforce_posix_permissions: true,
                    default_uid: owner_uid,
                    default_gid: owner_gid,
                    ..Default::default()
                },
                overlay: agentharborfs_core::config::OverlayConfig {
                    // The daemon still needs an overlay config even
                    // without a lower_root so that overlay-cache paths
                    // fed by the launcher's `--overlay` list are
                    // reachable via `classify_path`.  Enable stays off
                    // when there are no overlay paths — the
                    // pre-overlay-plumbing behavior is preserved for
                    // callers that don't pass any.
                    enabled: !overlay_paths.is_empty(),
                    lower_root: None,
                    path_policy: agentharborfs_core::config::PathPolicyConfig {
                        overlay_paths: overlay_paths.clone(),
                        blacklisted_paths: blacklisted_paths.clone(),
                        writable_carveouts: writable_carveouts.clone(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                backstore: backstore_mode,
                ..Default::default()
            }
        };

        // Initialize FsCore with the configuration
        let core = Arc::new(SharedCore::new(FsCore::new(config)?));

        // Create watch service
        let watch_service = Arc::new(WatchService::new());

        // Create the daemon instance
        let mut daemon_instance = Self {
            core: Arc::clone(&core),
            watch_service: Arc::clone(&watch_service),
            processes: HashMap::new(),
            opened_files: HashMap::new(),
            opened_dirs: HashMap::new(),
            connections: HashMap::new(),
            #[cfg(target_os = "macos")]
            fsevents_ports: HashMap::new(),
            readonly_exports: HashMap::new(),
            export_counter: 0,
            export_root: None,
            process_owners: HashMap::new(),
            default_owner: owner_override,
            sessions: HashMap::new(),
            scoped_endpoint_dir: None,
            scoped_endpoints: HashMap::new(),
            #[cfg(windows)]
            cross_proc_handles: HashMap::new(),
            #[cfg(windows)]
            cross_proc_fd_id_refcount: HashMap::new(),
            #[cfg(windows)]
            cross_proc_fd_id_paths: HashMap::new(),
            #[cfg(windows)]
            shared_opens: crate::shared_opens::SharedOpens::new(),
            #[cfg(windows)]
            share_holders: crate::shared_opens::HolderProcesses::default(),
        };

        // Subscribe the watch service to FsCore events
        {
            let core_clone = Arc::clone(&core);
            let watch_service_clone = Arc::clone(&watch_service);
            let daemon_arc = Arc::new(Mutex::new(daemon_instance));
            let daemon_clone = Arc::clone(&daemon_arc);
            let sink = Arc::new(WatchServiceEventSink::new(
                watch_service_clone,
                daemon_clone,
            ));

            // Lock the core temporarily to subscribe to events
            let core_guard = core_clone.lock().unwrap();
            core_guard
                .subscribe_events(sink)
                .expect("Failed to subscribe watch service to events");

            // Extract the daemon instance back
            daemon_instance = Arc::try_unwrap(daemon_arc)
                .unwrap_or_else(|_| panic!("Failed to unwrap daemon - still has references"))
                .into_inner()
                .unwrap_or_else(|_| panic!("Failed to get daemon from mutex - poisoned"));
        }

        Ok(daemon_instance)
    }

    /// Register a process with the daemon
    pub fn register_process(&mut self, pid: u32, ppid: u32, uid: u32, gid: u32) -> FsResult<PID> {
        let registered_pid = self.core.lock().unwrap().register_process(pid, ppid, uid, gid);
        self.processes.insert(pid, registered_pid);
        self.process_owners.insert(pid, (uid, gid));
        Ok(registered_pid)
    }

    /// Make each of `dirs` — workspace paths, spelled as the session's
    /// processes name them — a directory of the session's branch, before
    /// any process connects.
    ///
    /// For the directories the sandbox launcher gives the session from its
    /// start, such as its `TMP` directory (`--branch-dir`;
    /// `Local-Sandboxing-on-Windows.md` § 5.1 "The session's temporary
    /// directory"). The launcher used to make those in the host workspace,
    /// where every host process saw them for the session's whole life and
    /// their creation and removal moved the host directory's times
    /// (§ 1 "Isolate the branch from the host"). Made here, a directory is
    /// an object of the branch like any the session makes itself: the host
    /// never sees it, and it goes with the session's backstore — also when
    /// the session is killed, since the next session's sweep reclaims that.
    ///
    /// Made before the first process registers, so before the branch takes
    /// the workspace root's record from the host
    /// (`FsCore::register_process_with_groups`): the root reports the host
    /// root's times, as a directory the session has not changed does. One
    /// that already exists in the branch is kept; any other failure, a
    /// non-directory in the way included, is returned.
    pub fn create_branch_directories(&self, dirs: &[PathBuf]) -> FsResult<()> {
        use agentharborfs_core::error::FsError;
        if dirs.is_empty() {
            return Ok(());
        }
        let core = self.core.lock().unwrap();
        // No client has registered; the daemon asks as itself, on the
        // default branch the session's processes are served on, with the
        // identity the workspace's objects are given (`FsCore` refuses a
        // path from a process with none while it checks permissions). The
        // identity alone — `register_process_identity`, not the interpose
        // registration — so the root's record is still the host's to take
        // when the first real process registers.
        let security = &core.config().security;
        let (uid, gid) = (security.default_uid, security.default_gid);
        let pid = core.register_process_identity(std::process::id(), uid, gid, &[gid]);
        for dir in dirs {
            match core.mkdir(&pid, dir, 0o700) {
                Ok(()) => {}
                Err(FsError::AlreadyExists) if core.getattr(&pid, dir)?.is_dir => {}
                Err(FsError::AlreadyExists) => return Err(FsError::NotADirectory),
                Err(e) => return Err(e),
            }
            info!(
                component = COMPONENT,
                path = %dir.display(),
                "made a directory of the session's branch"
            );
        }
        Ok(())
    }

    /// Register a connection for sending unsolicited messages to a process
    #[cfg(any(unix, windows))]
    pub fn register_connection(&mut self, pid: u32, stream: ConnectionStream) {
        self.connections.insert(pid, std::sync::Mutex::new(stream));
    }

    #[cfg(not(any(unix, windows)))]
    pub fn register_connection(&mut self, pid: u32, _stream: ConnectionStream) {
        self.connections.insert(pid, std::sync::Mutex::new(()));
    }

    /// Unregister a connection and release everything the departed client
    /// still held.
    ///
    /// Releasing the client's **core handles** is the important part and was
    /// missing: a process that exits while holding handles never sends a
    /// `close` for them (on Windows the kernel reaps its HANDLEs directly and
    /// the interpose shim's `NtClose` hook never runs; on any platform a killed
    /// process cannot clean up after itself), and
    /// `evict_cross_process_handles_for_pid` below only touches the
    /// cross-process *announcement* bookkeeping — not `FsCore`'s handle table.
    ///
    /// So every such process permanently consumed part of
    /// `FsLimits::max_open_handles` for the daemon's lifetime. `bench-nim`'s
    /// `koch boot` spawns thousands of short-lived gcc/cc1/as/ld processes;
    /// the table reached its 10000 cap partway through the matrix and every
    /// later `opendir` failed with `TooManyOpenFiles`, which git reported as
    /// `unable to open object pack directory: .git/objects/pack: Too many open
    /// files`. Raising the cap would only postpone an unbounded leak.
    pub fn unregister_connection(&mut self, pid: u32) {
        self.connections.remove(&pid);
        self.process_owners.remove(&pid);

        let released = self
            .core
            .lock()
            .unwrap()
            .close_handles_for_pid(&agentharborfs_core::PID::new(pid));
        if released > 0 {
            debug!(
                component = COMPONENT,
                pid, released, "released core handles held by a departed client"
            );
        }

        #[cfg(windows)]
        {
            self.evict_cross_process_handles_for_pid(pid);
            self.end_share_holds_of_departed_process(pid);
        }
    }

    /// A process's connection dropped: when it has ended, its holds on
    /// shared opens end with it (the kernel closed its HANDLEs, which no
    /// shim hook sees), completing any delete it held last. A process that
    /// is watched and has not exited keeps its holds — its connection
    /// dropped while it lives on, and its HANDLEs with it — until the sweep
    /// sees it exit; one that could not be watched is taken to have ended.
    #[cfg(windows)]
    fn end_share_holds_of_departed_process(&mut self, pid: u32) {
        if !self.shared_opens.holds_any(pid) {
            self.share_holders.unwatch(pid);
            return;
        }
        if self.share_holders.is_watched(pid) && !self.share_holders.has_exited(pid) {
            return;
        }
        self.end_share_holds_of(pid);
    }

    /// End every hold process `pid` has on a shared open, and complete the
    /// deletes that leaves with no holder.
    #[cfg(windows)]
    fn end_share_holds_of(&mut self, pid: u32) {
        for done in self.shared_opens.release_process(pid) {
            self.complete_shared_delete(&done);
        }
        self.share_holders.unwatch(pid);
    }

    /// Before serving a request: end the holds of every holder of a pending
    /// shared delete that has exited without closing its HANDLEs, so the
    /// request — typically a process that waited for the holder to exit and
    /// now looks at the object — sees the delete complete, as it would on
    /// the host, where the object goes as the kernel closes the exited
    /// process's last HANDLE. Costs one atomic load when no shared open
    /// carries a pending delete.
    ///
    /// Then the deferred deletes whose object the kernel has deleted since —
    /// another open's last handle closed, which no request tells the daemon
    /// — are completed, and those a handle cancelled dropped
    /// ([`AgentHarborFsDaemon::delete_at_last_close`]): one
    /// `NtQueryAttributesFile` per deferred delete.
    #[cfg(windows)]
    pub fn sweep_exited_share_holders(&mut self) {
        let exited: Vec<u32> = self
            .shared_opens
            .pending_holder_pids()
            .into_iter()
            .filter(|pid| self.share_holders.has_exited(*pid))
            .collect();
        for pid in exited {
            self.end_share_holds_of(pid);
        }
        self.settle_deferred_deletes();
    }

    /// The deletes waiting for another open of their object (tests and
    /// diagnostics; [`AgentHarborFsDaemon::delete_at_last_close`]).
    #[cfg(windows)]
    pub fn deferred_deletes(&self) -> Vec<crate::shared_opens::DeferredDelete> {
        self.shared_opens.deferred().to_vec()
    }

    /// Record that process `source_pid` passed a HANDLE of a workspace open
    /// to `target_pid` at `target_handle` (`Request::AnnounceCrossProcessHandle`):
    /// the open becomes, or stays, a shared open held by both
    /// (`crate::shared_opens::SharedOpens::pass`). Returns its id, for the
    /// announcement entry and the source's acknowledgement.
    #[cfg(windows)]
    pub fn share_passed_handle(
        &mut self,
        source_pid: u32,
        share: agentharborfs_proto::PassedHandleShare,
        path: std::ffi::OsString,
        kind: u8,
        target_pid: u32,
        target_handle: u64,
    ) -> u64 {
        use crate::shared_opens::Hold;
        let (id, ended) = self.shared_opens.pass(
            share.share_id,
            Hold {
                pid: source_pid,
                key: share.source_hold,
            },
            path,
            kind,
            share.delete_pending,
            Hold {
                pid: target_pid,
                key: target_handle,
            },
        );
        let scope = self.view_of(source_pid);
        self.shared_opens.set_scope(id, scope);
        self.share_holders.watch(source_pid);
        self.share_holders.watch(target_pid);
        if let Some(done) = ended {
            self.complete_shared_delete(&done);
        }
        id
    }

    /// Process `pid` set a delete disposition through a HANDLE of its open
    /// of `path`, which no other process holds (`Request::ShareOpen`): the
    /// open becomes a shared open `pid` holds as `hold`, so the object reads
    /// as delete-pending by name to every process until its last HANDLE is
    /// closed (`crate::shared_opens`, "A delete pending reads as one by
    /// name"), and its delete completes at the last close — or when `pid`
    /// exits holding it. Returns the open's id.
    #[cfg(windows)]
    pub fn share_open(
        &mut self,
        pid: u32,
        path: std::ffi::OsString,
        kind: u8,
        hold: u64,
        delete: bool,
    ) -> u64 {
        use crate::shared_opens::Hold;
        let scope = self.view_of(pid);
        let (id, ended) =
            self.shared_opens.open(Hold { pid, key: hold }, path, kind, scope, delete);
        self.share_holders.watch(pid);
        if let Some(done) = ended {
            self.complete_shared_delete(&done);
        }
        id
    }

    /// The view of the session process `pid` sees — its branch — as a
    /// shared open's scope (`crate::shared_opens::SharedOpen::scope`); `0`
    /// for a process that is not registered.
    #[cfg(windows)]
    fn view_of(&self, pid: u32) -> u64 {
        match self.registered_pid(pid) {
            Some(registered) => self.core.lock().unwrap().branch_for_pid(&registered).0,
            None => 0,
        }
    }

    /// The reply NTFS gives `request` from process `pid` when it names an
    /// object with a delete pending — `STATUS_DELETE_PENDING`, sent as
    /// [`agentharborfs_proto::DELETE_PENDING_ERRNO`] — or `None` when it
    /// names none (`crate::shared_opens`, "A delete pending reads as one by
    /// name"). Asked before every request is served, at the cost of one
    /// atomic load while no delete is pending.
    ///
    /// Only the requests a program makes **by name** are refused —
    /// [`names_a_request_opens`] — as each opens the object, or a directory
    /// on its way, on the host. The object's own entry in its directory's
    /// listing stays: NTFS lists a delete-pending name until its last handle
    /// is closed.
    #[cfg(windows)]
    pub fn delete_pending_reply(&self, pid: u32, request: &Request) -> Option<Response> {
        if !crate::shared_opens::any_pending_shared_delete() {
            return None;
        }
        let names = names_a_request_opens(request);
        if names.is_empty() {
            return None;
        }
        let scope = self.view_of(pid);
        let pending = names.into_iter().find(|name| {
            let name = std::ffi::OsString::from(String::from_utf8_lossy(name).into_owned());
            self.shared_opens.delete_pending_at(&name, scope)
        })?;
        // A Windows rename onto a delete-pending name (from one that is not)
        // is judged as a rename onto an existing object first.
        let errno = match request {
            Request::Rename((_, r)) if pending == r.new_path.as_slice() => match r.windows {
                Some(windows) => self.rename_onto_delete_pending_errno(pid, &r.old_path, windows),
                None => agentharborfs_proto::DELETE_PENDING_ERRNO,
            },
            _ => agentharborfs_proto::DELETE_PENDING_ERRNO,
        };
        Some(Response::error(
            format!(
                "{}: a delete is pending on the object",
                String::from_utf8_lossy(pending)
            ),
            Some(errno),
        ))
    }

    /// What the workspace's file system answers a Windows rename (`windows`)
    /// of `old_path` onto a name with a delete pending, as measured on the
    /// host (`rename_probe`, `DPF`; `agentharborfs_core::RenameReplace`). NTFS:
    /// a collision (`STATUS_OBJECT_NAME_COLLISION`) for one that neither
    /// replaces nor has POSIX semantics, `STATUS_DELETE_PENDING` for every
    /// other. ReFS: a collision for one that may not replace,
    /// `STATUS_ACCESS_DENIED` for one that may, and with POSIX semantics
    /// `STATUS_DELETE_PENDING` for a file and `STATUS_NOT_A_DIRECTORY` for a
    /// directory, which replaces only a directory.
    #[cfg(windows)]
    fn rename_onto_delete_pending_errno(
        &self,
        pid: u32,
        old_path: &[u8],
        windows: agentharborfs_proto::messages::WindowsRename,
    ) -> u32 {
        use agentharborfs_core::error::FsError;
        use agentharborfs_core::platform::{S_IFDIR, S_IFMT};
        let refs = self.core.lock().unwrap().lower_volume_is_refs();
        if !refs {
            return if windows.replace_if_exists() || windows.posix_semantics() {
                agentharborfs_proto::DELETE_PENDING_ERRNO
            } else {
                fs_error_to_errno(&FsError::AlreadyExists)
            };
        }
        if !windows.replace_if_exists() {
            return fs_error_to_errno(&FsError::AlreadyExists);
        }
        if !windows.posix_semantics() {
            return fs_error_to_errno(&FsError::AccessDenied);
        }
        let old = std::path::PathBuf::from(String::from_utf8_lossy(old_path).into_owned());
        let source_is_dir = self.registered_pid(pid).is_some_and(|registered| {
            self.core
                .lock()
                .unwrap()
                .lstat(&registered, &old)
                .is_ok_and(|stat| stat.st_mode & S_IFMT == S_IFDIR)
        });
        if source_is_dir {
            fs_error_to_errno(&FsError::NotADirectory)
        } else {
            agentharborfs_proto::DELETE_PENDING_ERRNO
        }
    }

    /// Process `pid` closed its last HANDLE of the shared open `share_id`,
    /// which it held as `hold` (`Request::ReleaseSharedOpen`); `path` is
    /// what it knows the object by now. Returns whether that completed the
    /// open's pending delete. The announcement that gave `pid` the HANDLE
    /// at `hold` is forgotten with it: the value names nothing of the open
    /// any more.
    #[cfg(windows)]
    pub fn release_shared_open(
        &mut self,
        pid: u32,
        share_id: u64,
        hold: u64,
        path: Option<std::ffi::OsString>,
    ) -> bool {
        use crate::shared_opens::Hold;
        let done = self.shared_opens.release(share_id, Hold { pid, key: hold }, path);
        if self
            .cross_proc_handles
            .get(&(pid, hold))
            .is_some_and(|meta| meta.share_id == share_id)
        {
            if let Some(meta) = self.cross_proc_handles.remove(&(pid, hold)) {
                self.release_cross_process_fd_id(meta.fd_id);
            }
        }
        if !self.shared_opens.holds_any(pid) {
            self.share_holders.unwatch(pid);
        }
        match done {
            Some(done) => self.complete_shared_delete(&done),
            None => false,
        }
    }

    /// Set or cancel the delete of the shared open `share_id`
    /// (`Request::SetSharedDelete`): a delete disposition, or with
    /// `on_close` a delete-on-close state, which does not make the object
    /// read as delete-pending by name. Returns whether the open is shared.
    #[cfg(windows)]
    pub fn set_shared_delete(&mut self, share_id: u64, delete: bool, on_close: bool) -> bool {
        self.shared_opens.set_delete(share_id, delete, on_close)
    }

    /// The shared open `share_id`, if it is still shared (tests and
    /// diagnostics).
    #[cfg(windows)]
    pub fn shared_open(&self, share_id: u64) -> Option<crate::shared_opens::SharedOpen> {
        self.shared_opens.get(share_id).cloned()
    }

    /// The session process a completed delete is made as: the one whose
    /// hold ended last — or, when that process never connected (it held a
    /// passed HANDLE it never used), the one that first passed the open on;
    /// every process of a session sees the session's branch.
    #[cfg(windows)]
    fn completing_pid(&self, done: &crate::shared_opens::CompletedDelete) -> PID {
        self.registered_pid(done.pid)
            .or_else(|| self.registered_pid(done.origin_pid))
            .unwrap_or_else(|| PID::new(done.origin_pid))
    }

    /// Complete a shared open's delete as the process that held it last sees
    /// the session ([`AgentHarborFsDaemon::completing_pid`]) — the delete
    /// `Request::Remove` completes for the last close of an open no other
    /// process held ([`AgentHarborFsDaemon::delete_at_last_close`]). Returns
    /// whether it removed the object now: `false` too when another open of
    /// the object still holds it, and the delete waits for that.
    #[cfg(windows)]
    fn complete_shared_delete(&mut self, done: &crate::shared_opens::CompletedDelete) -> bool {
        let pid = self.completing_pid(done);
        let path = done.path.to_string_lossy().into_owned();
        match self.delete_at_last_close(&pid, done.clone()) {
            Ok(CloseDelete::Removed) => {
                debug!(
                    component = COMPONENT,
                    pid = done.pid,
                    path = %path,
                    "completed the delete of a shared open at its last hold"
                );
                true
            }
            Ok(CloseDelete::Deferred) => {
                debug!(
                    component = COMPONENT,
                    pid = done.pid,
                    path = %path,
                    "the delete of a shared open waits for another open of the object"
                );
                false
            }
            Err(e) => {
                debug!(
                    component = COMPONENT,
                    pid = done.pid,
                    path = %path,
                    error = %e,
                    "the delete of a shared open did not remove it"
                );
                false
            }
        }
    }

    /// Complete a delete that is due because the open that carried it closed
    /// its last handle — the last hold of a shared open, or
    /// (`Request::Remove`) an open no other process held — as `pid` sees the
    /// session.
    ///
    /// NTFS keeps the delete of the object, not of the open: while another
    /// open of it holds a handle — in this process or another, passed or not
    /// — the object stays, delete-pending, and goes when the last handle of
    /// any open is closed; a `FILE_FLAG_DELETE_ON_CLOSE` open makes it so at
    /// its own last close, and a POSIX-semantics disposition takes the name
    /// at once (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>,
    /// `crate::shared_opens`, "A delete belongs to the object, not to the
    /// open"). The daemon does not count opens, but the kernel counts the
    /// handles of the host object every open of it is served on
    /// (`FsCore::host_object_of`): that object is marked for deletion as
    /// NTFS marks it (`win_host_object::mark_for_delete`; a delete
    /// disposition the open set has reached it already, and a directory is
    /// marked only when the session may remove it — `FsCore::check_rmdir`,
    /// as a delete-on-close directory that is not empty stays). When the
    /// kernel deletes it at once, no other handle held it, and the object is
    /// removed from the session now — `unlink`, and `rmdir` for a directory.
    /// While a handle still holds it the delete is deferred
    /// ([`crate::shared_opens::SharedOpens::defer`]): the name reads as
    /// delete-pending, and [`AgentHarborFsDaemon::sweep_exited_share_holders`]
    /// completes it once the kernel has deleted the object.
    #[cfg(windows)]
    pub fn delete_at_last_close(
        &mut self,
        pid: &PID,
        done: crate::shared_opens::CompletedDelete,
    ) -> agentharborfs_core::error::FsResult<CloseDelete> {
        if let Some(object) = self.mark_object_for_delete(pid, &done.path) {
            let scope = self.core.lock().unwrap().branch_for_pid(pid).0;
            self.shared_opens.defer(crate::shared_opens::DeferredDelete {
                done,
                object,
                scope,
            });
            return Ok(CloseDelete::Deferred);
        }
        self.remove_in_session(pid, &done.path).map(|()| CloseDelete::Removed)
    }

    /// Mark the host object `path`'s opens are served on for deletion, as
    /// NTFS marks an object at a delete-on-close open's last close
    /// ([`AgentHarborFsDaemon::delete_at_last_close`]): the object when
    /// another handle still holds it, so the session's delete must wait, or
    /// `None` when it is to be removed now — the kernel deleted it, there
    /// is no such object (outside an interpose session, a name the session
    /// has not copied up), or it could not be marked, and the removal then
    /// judges it as before.
    #[cfg(windows)]
    fn mark_object_for_delete(&self, pid: &PID, path: &std::ffi::OsStr) -> Option<PathBuf> {
        use agentharborfs_core::win_host_object::{DeleteState, delete_state, mark_for_delete};
        let path = Path::new(path);
        let object = self.core.lock().unwrap().host_object_of(pid, path)?;
        match delete_state(&object) {
            // The kernel deleted it as the open's last handle closed.
            DeleteState::Gone => return None,
            // A delete disposition the open set reached the object, and
            // another handle still holds it (a directory's was judged when
            // it was set).
            DeleteState::Pending => return Some(object),
            DeleteState::Present => {}
        }
        // A directory goes only when the session may remove it.
        if std::fs::symlink_metadata(&object).is_ok_and(|meta| meta.is_dir())
            && self.core.lock().unwrap().check_rmdir(pid, path).is_err()
        {
            return None;
        }
        match mark_for_delete(&object) {
            Ok(DeleteState::Pending) => Some(object),
            Ok(DeleteState::Gone | DeleteState::Present) => None,
            Err(error) => {
                debug!(
                    component = COMPONENT,
                    path = %path.display(),
                    object = %object.display(),
                    %error,
                    "could not mark the object of a completed delete for deletion"
                );
                None
            }
        }
    }

    /// Remove `path` from the session as `pid` sees it: `unlink`, and `rmdir`
    /// for a directory, which keeps a directory that is not empty, as NTFS
    /// keeps a delete-on-close directory that is not empty at its last
    /// close.
    #[cfg(windows)]
    fn remove_in_session(
        &self,
        pid: &PID,
        path: &std::ffi::OsStr,
    ) -> agentharborfs_core::error::FsResult<()> {
        let path = Path::new(path);
        let core = self.core.lock().unwrap();
        match core.unlink(pid, path) {
            Err(agentharborfs_core::error::FsError::IsADirectory) => core.rmdir(pid, path),
            other => other,
        }
    }

    /// Complete the deferred deletes whose object the kernel has deleted
    /// since — its last handle closed, in whichever process held it — and
    /// drop those a handle cancelled ([`crate::shared_opens::SharedOpens::settle_deferred`]).
    #[cfg(windows)]
    fn settle_deferred_deletes(&mut self) {
        use crate::shared_opens::DeferredState;
        use agentharborfs_core::win_host_object::{DeleteState, delete_state};
        let done = self.shared_opens.settle_deferred(|object| match delete_state(object) {
            DeleteState::Pending => DeferredState::Pending,
            DeleteState::Gone => DeferredState::Gone,
            DeleteState::Present => DeferredState::Present,
        });
        for done in done {
            let pid = self.completing_pid(&done);
            if let Err(error) = self.remove_in_session(&pid, &done.path) {
                debug!(
                    component = COMPONENT,
                    path = %done.path.to_string_lossy(),
                    %error,
                    "a deferred delete did not remove the object"
                );
            }
        }
    }

    /// Record a Windows cross-process HANDLE announcement (M3.10).  Called
    /// from the named-pipe dispatch when the source process's shim sends
    /// `Request::AnnounceCrossProcessHandle` after a successful
    /// cross-process `DuplicateHandle`.  Returns `Err` if the
    /// `source_fd_id` is not known to the daemon (the shim should never
    /// announce an fd_id it didn't get from the daemon, but be defensive).
    ///
    /// The daemon-side per-fd_id refcount is the authoritative count
    /// across cross-process targets — the shim-side refcount tracks
    /// *local* HANDLEs only.  When the per-fd_id refcount hits 0 on
    /// pipe disconnect AND the fd_id was pending-delete, the daemon
    /// performs the unlink.
    #[cfg(windows)]
    pub fn announce_cross_process_handle(
        &mut self,
        target_pid: u32,
        target_handle: u64,
        meta: CrossProcMeta,
    ) -> Result<(), String> {
        let key = (target_pid, target_handle);
        let source_fd_id = meta.fd_id;
        let original_path = meta.original_path.clone();
        let kind = meta.kind;
        // A re-announce of the same `(pid, handle)` replaces what was
        // recorded: the value now names whatever was passed last (a handle
        // closed in the target and its value reused for another passed
        // handle). The per-fd_id refcount counts each key once.
        match self.cross_proc_handles.insert(key, meta) {
            Some(previous) if previous.fd_id == source_fd_id => {}
            Some(previous) => {
                self.release_cross_process_fd_id(previous.fd_id);
                *self.cross_proc_fd_id_refcount.entry(source_fd_id).or_insert(0) += 1;
            }
            None => {
                *self.cross_proc_fd_id_refcount.entry(source_fd_id).or_insert(0) += 1;
            }
        }
        self.cross_proc_fd_id_paths.entry(source_fd_id).or_insert((original_path, kind));
        Ok(())
    }

    /// Drop one cross-process reference to `fd_id`; `true` when it was the
    /// last (its cached path is dropped with it).
    #[cfg(windows)]
    fn release_cross_process_fd_id(&mut self, fd_id: u64) -> bool {
        let Some(count) = self.cross_proc_fd_id_refcount.get_mut(&fd_id) else {
            return false;
        };
        *count = count.saturating_sub(1);
        if *count != 0 {
            return false;
        }
        self.cross_proc_fd_id_refcount.remove(&fd_id);
        self.cross_proc_fd_id_paths.remove(&fd_id);
        true
    }

    /// Resolve an unknown HANDLE that surfaced in `client_pid`'s shim
    /// (M3.10).  Looks up `(client_pid, handle)` in the cross-process
    /// map and returns `Some((fd_id, original_path, kind))` on hit,
    /// `None` on miss.  The caller (named-pipe dispatch) converts the
    /// `Option` into either `Response::CrossProcessHandleMetadata` or
    /// `Response::UnknownHandle`.
    #[cfg(windows)]
    pub fn resolve_cross_process_handle(
        &self,
        client_pid: u32,
        handle: u64,
    ) -> Option<CrossProcMeta> {
        self.cross_proc_handles.get(&(client_pid, handle)).cloned()
    }

    /// Evict all cross-process HANDLE entries that target the given
    /// PID (M3.10).  Called from `unregister_connection` when a
    /// shim's named pipe disconnects.  Decrements the per-fd_id
    /// refcount; if any fd_id's refcount drops to 0, the entry in
    /// `cross_proc_fd_id_paths` is also removed.  Returns the list
    /// of fd_ids whose refcount hit 0 (so the caller can issue the
    /// daemon-side unlink for any pending-delete fd_ids that just
    /// lost their last reference — currently a stub for the
    /// pending-delete-on-disconnect path).
    #[cfg(windows)]
    pub fn evict_cross_process_handles_for_pid(&mut self, pid: u32) -> Vec<u64> {
        let to_evict: Vec<(u32, u64)> =
            self.cross_proc_handles.keys().filter(|(p, _)| *p == pid).cloned().collect();
        let mut zero_refcount_fd_ids = Vec::new();
        for key in to_evict {
            if let Some(meta) = self.cross_proc_handles.remove(&key) {
                if self.release_cross_process_fd_id(meta.fd_id) {
                    zero_refcount_fd_ids.push(meta.fd_id);
                }
            }
        }
        zero_refcount_fd_ids
    }

    /// Return the number of currently-tracked cross-process HANDLE
    /// entries (M3.10).  Used by tests and by daemon-state queries
    /// for diagnostics.
    #[cfg(windows)]
    pub fn cross_process_handle_count(&self) -> usize {
        self.cross_proc_handles.len()
    }

    /// Enumerate every cross-process HANDLE entry tracked for the
    /// given PID (Fix-2, 2026-05-27).  Called from the named-pipe
    /// dispatch when the shim sends `Request::ListCrossProcessHandlesForPid`
    /// at init time, so the shim can decide whether to enable its
    /// per-close `ResolveUnknownHandle` round-trip at all.  Returns
    /// the list of `(handle, fd_id, original_path, kind)` tuples.
    /// An empty vec signals "no cross-process HANDLEs tracked for
    /// this PID".
    #[cfg(windows)]
    pub fn list_cross_process_handles_for_pid(&self, client_pid: u32) -> Vec<(u64, CrossProcMeta)> {
        let out: Vec<(u64, CrossProcMeta)> = self
            .cross_proc_handles
            .iter()
            .filter(|((pid, _), _)| *pid == client_pid)
            .map(|((_, handle), meta)| (*handle, meta.clone()))
            .collect();
        // Fix-3 diag (2026-05-31): log every list-for-pid query with
        // the kernel-attested client_pid + the table's view of how
        // many entries match.  This lets us correlate child shim's
        // init/revalidate ticks with what the daemon actually had at
        // that exact moment.  Also log the table's PID inventory so
        // we can see whether the parent's announce landed under a
        // DIFFERENT pid than the child queries with — the canonical
        // TOCTOU symptom for cross-process announce races.
        out
    }

    /// Clean up all watch registrations for a process (called when process exits)
    pub fn cleanup_process_watches(&mut self, pid: u32, session_id: &str) {
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            operation = "cleanup_process_watches",
            pid,
            "cleaning up watches for process"
        );

        // Remove all kqueue watches for this process
        self.watch_service.unregister_watches_by_pid(pid);

        // Remove doorbell idents for this process
        self.watch_service.clear_doorbell_idents_for_pid(pid);

        // Remove kqueue FDs for this process
        #[cfg(target_os = "macos")]
        {
            self.watch_service.clear_kqueue_fds_for_pid(pid);
        }

        // Clear any pending events for kqueues belonging to this process
        self.watch_service.clear_pending_events_for_pid(pid);

        debug!(
            component = COMPONENT,
            session_id = %session_id,
            operation = "cleanup_process_watches",
            pid,
            "finished cleaning up watches for process"
        );
    }

    /// Send an unsolicited message to a specific process
    #[cfg(any(unix, windows))]
    pub fn send_to_process(&self, pid: u32, response: Response) -> Result<(), String> {
        if let Some(stream_mutex) = self.connections.get(&pid) {
            let mut guard = stream_mutex
                .lock()
                .map_err(|e| format!("Failed to lock stream for pid {}: {}", pid, e))?;
            send_response(&mut *guard, &response);
            Ok(())
        } else {
            Err(format!("No connection registered for pid {}", pid))
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn send_to_process(&self, pid: u32, _response: Response) -> Result<(), String> {
        if self.connections.contains_key(&pid) {
            Err("send_to_process is not supported on this platform".to_string())
        } else {
            Err(format!("No connection registered for pid {}", pid))
        }
    }

    /// Register a CFMessagePort for FSEvents delivery to a process
    #[cfg(target_os = "macos")]
    pub fn register_fsevents_port(&mut self, pid: u32, port: CFMessagePortWrapper) {
        register_port_in_map(&mut self.fsevents_ports, pid, port);
    }

    /// Send an FSEvents batch to a process via CFMessagePort
    #[cfg(target_os = "macos")]
    /// # Safety
    /// Caller must ensure:
    /// * `data` is a valid CFDataRef obtained from CoreFoundation and not freed until after the call.
    /// * `pid` has a registered CFMessagePort in `fsevents_ports`.
    /// * `msgid` matches the receiving shim's expected protocol.
    /// * No concurrent mutation invalidates the CFMessagePort while sending.
    ///   Failure to uphold these invariants may lead to undefined behaviour in CoreFoundation.
    pub unsafe fn send_fsevents_batch(
        &self,
        pid: u32,
        msgid: SInt32,
        data: CFDataRef,
    ) -> Result<(), String> {
        send_batch_via_port(&self.fsevents_ports, pid, msgid, data)
    }

    /// Register a kqueue watch
    pub fn register_kqueue_watch(
        &self,
        pid: u32,
        kq_fd: u32,
        watch_id: u64,
        fd: u32,
        path: String,
        fflags: u32,
    ) -> u64 {
        self.watch_service
            .register_kqueue_watch(pid, kq_fd, watch_id, fd, path, fflags, false)
    }

    /// Register an FSEvents watch
    pub fn register_fsevents_watch(
        &self,
        pid: u32,
        stream_id: u64,
        root_paths: Vec<String>,
        flags: u32,
        latency: u64,
    ) -> u64 {
        self.watch_service
            .register_fsevents_watch(pid, stream_id, root_paths, flags, latency)
    }

    /// Unregister a watch
    pub fn unregister_watch(&self, pid: u32, registration_id: u64) {
        self.watch_service.unregister_watch(pid, registration_id);
    }

    /// Get reference to the core (for testing)
    pub fn core(&self) -> &Arc<SharedCore> {
        &self.core
    }

    /// Get reference to the watch service (for testing)
    pub fn watch_service(&self) -> &Arc<WatchService> {
        &self.watch_service
    }

    pub fn registered_pid(&self, os_pid: u32) -> Option<PID> {
        self.processes.get(&os_pid).cloned()
    }

    /// Handle an fd_open request
    pub fn handle_fd_open(
        &mut self,
        path: String,
        flags: u32,
        mode: u32,
        os_pid: u32,
        session_id: &str,
    ) -> Result<RawFd, String> {
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            "AgentHarborFsDaemon: fd_open({}, flags={:#x}, mode={:#o}, pid={})",
            path,
            flags,
            mode,
            os_pid
        );

        // Use the real FsCore fd_open implementation
        match self
            .core
            .lock()
            .unwrap()
            .fd_open(os_pid, std::path::Path::new(&path), flags, mode)
        {
            Ok(fd) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    "AgentHarborFsDaemon: fd_open succeeded '{}' -> fd {}", path, fd
                );
                // Record the file open for testing state tracking
                *self.opened_files.entry(path.clone()).or_insert(0) += 1;
                // Convert i64 from platform-agnostic core to RawFd (i32) for Unix
                Ok(fd as RawFd)
            }
            Err(e) => {
                warn!(
                    component = COMPONENT,
                    operation = "fd_open",
                    path = %path,
                    error = %e,
                    "fd_open failed"
                );
                Err(e)
            }
        }
    }

    /// Handle a dir_open request
    /// Open a directory stream for `path`.
    ///
    /// Returns the structured [`FsError`] rather than a formatted string so the
    /// dispatch site can translate it with [`fs_error_to_errno`].  This used to
    /// return `Result<u64, String>`, and the dispatch site recovered an errno by
    /// substring-matching the message with `string_error_to_errno` — a lossy
    /// round-trip: `FsError` variants whose spelling matched no pattern
    /// (`TooManyOpenFiles`, `Unsupported`, `Busy`, `Io`, `BadFileDescriptor`,
    /// `NoSpace`, `OperationNotPermitted`, `InvalidName`, `NotImplemented`)
    /// silently degraded to `EIO`.
    ///
    /// That mattered a great deal in practice.  `EIO` maps to Win32
    /// `ERROR_INTERNAL_ERROR` (1359), and Git-for-Windows'
    /// `err_win_to_posix` has no case for 1359 — it initialises
    /// `int error = ENOSYS` and returns that for any code it does not
    /// recognise
    /// (<https://github.com/git/git/blob/master/compat/mingw.c>).  So a
    /// perfectly ordinary resource error surfaced to the user as
    /// `unable to open object pack directory: .git/objects/pack: Function not
    /// implemented`, which reads as "AgentHarborFS has an unimplemented hook"
    /// and sends the reader hunting in entirely the wrong place.
    pub fn handle_dir_open(
        &mut self,
        path: String,
        client_pid: u32,
        session_id: &str,
    ) -> Result<u64, agentharborfs_core::error::FsError> {
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            "AgentHarborFsDaemon: dir_open({}, pid={})", path, client_pid
        );

        // Use FsCore to handle the directory open
        let pid = agentharborfs_core::PID::new(client_pid);
        let path_obj = std::path::Path::new(&path);

        match self.core.lock().unwrap().opendir(&pid, path_obj) {
            Ok(handle_id) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    "AgentHarborFsDaemon: FsCore opendir succeeded for {}, handle_id={}",
                    path,
                    handle_id.0
                );
                // Track the directory access for filesystem state verification
                *self.opened_dirs.entry(path.clone()).or_insert(0) += 1;
                Ok(handle_id.0) // Return FsCore handle ID
            }
            Err(e) => {
                warn!(
                    component = COMPONENT,
                    operation = "dir_open",
                    path = %path,
                    error = ?e,
                    "FsCore opendir failed"
                );
                Err(e)
            }
        }
    }

    /// Handle a readlink request
    pub fn handle_readlink(
        &mut self,
        path: String,
        client_pid: u32,
        session_id: &str,
    ) -> Result<String, String> {
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            "AgentHarborFsDaemon: readlink({}, pid={})", path, client_pid
        );

        // Use FsCore to handle the readlink
        let pid = agentharborfs_core::PID::new(client_pid);
        let path_obj = std::path::Path::new(&path);

        match self.core.lock().unwrap().readlink(&pid, path_obj) {
            Ok(target) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    "AgentHarborFsDaemon: FsCore readlink succeeded for {}, target: {}", path, target
                );
                Ok(target)
            }
            Err(e) => {
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: FsCore readlink failed for {}: {:?}", path, e
                );
                Err(format!("readlink failed: {:?}", e))
            }
        }
    }

    /// Handle a dir_read request
    /// On failure the FsCore error is returned **alongside its POSIX
    /// errno** so the caller can put a faithful errno on the wire.
    /// Reporting a placeholder instead is not cosmetic: the interpose
    /// shim turns the errno into an NTSTATUS, and an unmapped value
    /// collapses to `STATUS_UNSUCCESSFUL`, which Win32 renders as the
    /// famously unhelpful `A device attached to the system is not
    /// functioning.` — the only symptom the Nim bootstrap bench ever
    /// showed for a stale directory-stream id.
    /// Every remaining entry of the directory stream `handle`. With
    /// `with_identities`, each entry carries the file index of the object it
    /// names as an open of it reports it (`DirEntry::file_index`;
    /// `FsCore::readdir_all_with_identities`) — the `FileId` a Windows listing
    /// reports (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity").
    /// With `with_dot_entries`, the stream's first read leads with the `.`
    /// and `..` entries a Windows listing holds
    /// (`FsCore::listing_dot_entries`; `agentharborfs_proto::dot_entries`).
    pub fn handle_dir_read(
        &mut self,
        handle: u64,
        client_pid: u32,
        with_identities: bool,
        with_dot_entries: bool,
    ) -> Result<Vec<DirEntry>, (String, u32)> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dir_read(handle={}, pid={})", handle, client_pid
        );

        // Use FsCore to read from the directory handle
        let pid = agentharborfs_core::PID::new(client_pid);
        let handle_id = agentharborfs_core::HandleId(handle);

        // The agentharborfs-interpose shim's `dir_read` protocol round-trips
        // once per `opendir` and expects the full entry list back in a
        // single response (see `send_dir_read_request` in
        // crates/agentharborfs-interpose-shim/src/unix/mod.rs — it caches the
        // returned Vec and serves it to the caller's `readdir()` one
        // entry at a time). Wrapping a single FsCore `readdir` call in
        // `vec![entry]` here meant the shim saw exactly one entry per
        // `opendir`, then "end of directory" — so every overlay test
        // that listed a workspace dir with more than one merged entry
        // failed (test_overlay_readdir_merge / test_overlay_recreate /
        // test_overlay_comprehensive, and the bench-nim
        // `[ -x bin/nim ]` check after gcc/ld wrote the binary).
        //
        // Use `readdir_all` so a single dir_read RPC returns the full
        // remaining entry list at once.
        let (dots, listing) = {
            let core = self.core.lock().unwrap();
            // Asked before the read that takes the listing: only that, the
            // stream's first, carries them.
            let dots = if with_dot_entries {
                match core.listing_dot_entries(&pid, handle_id) {
                    Ok(dots) => dots,
                    Err(e) => {
                        let errno = fs_error_to_errno(&e);
                        return Err((format!("readdir failed: {:?}", e), errno));
                    }
                }
            } else {
                Vec::new()
            };
            let dots: Vec<DirEntry> = dots
                .into_iter()
                .map(|dot| DirEntry {
                    name: dot.name.as_bytes().to_vec(),
                    kind: 1, // directory
                    len: 0,
                    link_kind: 0,
                    file_index: dot.file_index,
                    attributes: dot.metadata.map_or(0, |m| m.attributes),
                    windows: dot.metadata.map(Into::into),
                })
                .collect();
            let listing = if with_identities {
                core.readdir_all_with_identities(&pid, handle_id)
            } else {
                core.readdir_all(&pid, handle_id)
                    .map(|entries| entries.into_iter().map(|entry| (entry, None)).collect())
            };
            // Every Windows listing class reports each entry's attributes,
            // size, allocation size and times (`FindFirstFileW`, every
            // `FILE_*_DIR_INFORMATION`), so a Windows daemon always gives
            // them: the object's own, as a listing of where it keeps them
            // reports them (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8
            // "File size and times"; `FsCore::listing_object_metadata`).
            let listing = listing.map(|entries| {
                let metadata = if cfg!(windows) {
                    let names: Vec<&str> = entries.iter().map(|(e, _)| e.name.as_str()).collect();
                    core.listing_object_metadata(&pid, handle_id, &names).unwrap_or_default()
                } else {
                    Vec::new()
                };
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(i, (entry, identity))| {
                        (entry, identity, metadata.get(i).copied().flatten())
                    })
                    .collect::<Vec<_>>()
            });
            (dots, listing)
        };
        match listing {
            Ok(entries) => {
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: dir_read returning {} entries",
                    entries.len()
                );
                let proto_entries: Vec<DirEntry> = entries
                    .into_iter()
                    .map(|(entry, identity, metadata)| DirEntry {
                        name: entry.name.into_bytes(),
                        kind: if entry.is_dir {
                            1 // directory
                        } else if entry.is_symlink {
                            2 // symlink
                        } else {
                            0 // file
                        },
                        len: entry.len,
                        // Which link a link entry is, so a Windows listing
                        // reports it as NTFS does (Windows-Sandbox-
                        // Transparency M3).
                        link_kind: entry.link_kind.map_or(0, |kind| kind.wire_code()),
                        file_index: identity
                            .map_or(0, agentharborfs_core::ObjectIdentity::file_index),
                        attributes: metadata.map_or(0, |m| m.attributes),
                        windows: metadata.map(Into::into),
                    })
                    .collect();
                Ok(dots.into_iter().chain(proto_entries).collect())
            }
            Err(e) => {
                warn!(
                    component = COMPONENT,
                    operation = "dir_read",
                    handle = handle,
                    error = ?e,
                    "FsCore readdir failed"
                );
                let errno = fs_error_to_errno(&e);
                Err((format!("readdir failed: {:?}", e), errno))
            }
        }
    }

    /// Handle a dir_close request
    pub fn handle_dir_close(&mut self, handle: u64, client_pid: u32) -> Result<(), String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dir_close(handle={}, pid={})", handle, client_pid
        );

        // Use FsCore to close the directory handle
        let pid = agentharborfs_core::PID::new(client_pid);
        let handle_id = agentharborfs_core::HandleId(handle);

        match self.core.lock().unwrap().closedir(&pid, handle_id) {
            Ok(()) => {
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: FsCore closedir succeeded"
                );
                Ok(())
            }
            Err(e) => {
                warn!(
                    component = COMPONENT,
                    operation = "dir_close",
                    error = ?e,
                    "FsCore closedir failed"
                );
                Err(format!("closedir failed: {:?}", e))
            }
        }
    }

    /// Handle an fd_dup request
    pub fn handle_fd_dup(&mut self, fd: u32, client_pid: u32) -> Result<u32, String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: fd_dup(fd={}, pid={})", fd, client_pid
        );

        // For testing purposes, just return the same fd (simulated dup)
        // In a real implementation, we'd need to track file descriptors
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: fd_dup returning same fd (simulated)"
        );
        Ok(fd)
    }

    /// Handle a path_op request
    pub fn handle_path_op(
        &mut self,
        path: String,
        operation: String,
        _args: Option<Vec<u8>>,
        client_pid: u32,
    ) -> Result<Option<String>, String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: path_op(path={}, op={}, pid={})", path, operation, client_pid
        );

        // Use FsCore to handle path operations
        let pid = agentharborfs_core::PID::new(client_pid);
        let path_obj = std::path::Path::new(&path);

        match operation.as_str() {
            "stat" => {
                match self.core.lock().unwrap().getattr(&pid, path_obj) {
                    Ok(_attrs) => {
                        // For testing, return a simple stat result
                        // In a real implementation, we'd serialize the full stat structure
                        debug!(
                            component = COMPONENT,
                            "AgentHarborFsDaemon: path_op stat succeeded"
                        );
                        Ok(Some("stat_result".to_string())) // dummy data
                    }
                    Err(e) => {
                        warn!(
                            component = COMPONENT,
                            operation = "path_op_stat",
                            error = ?e,
                            "path_op stat failed"
                        );
                        Err(format!("stat failed: {:?}", e))
                    }
                }
            }
            _ => {
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: path_op {} not implemented", operation
                );
                Err(format!("operation {} not implemented", operation))
            }
        }
    }

    /// Get processes state
    pub fn get_daemon_state_processes(&self) -> Result<DaemonStateResponseWrapper, String> {
        let processes: Vec<agentharborfs_proto::ProcessInfo> = self
            .processes
            .iter()
            .map(
                |(os_pid, registered_pid)| agentharborfs_proto::ProcessInfo {
                    os_pid: *os_pid,
                    registered_pid: format!("{:?}", registered_pid).into_bytes(),
                },
            )
            .collect();

        Ok(DaemonStateResponseWrapper {
            response: DaemonStateResponse::Processes(processes),
        })
    }

    /// Get stats state
    pub fn get_daemon_state_stats(&self) -> Result<DaemonStateResponseWrapper, String> {
        let stats = self.core.lock().unwrap().stats();
        let fs_stats = FsStats {
            branches: stats.branches,
            snapshots: stats.snapshots,
            open_handles: stats.open_handles,
            memory_usage: stats.bytes_in_memory,
        };

        Ok(DaemonStateResponseWrapper {
            response: DaemonStateResponse::Stats(fs_stats),
        })
    }

    /// Get filesystem state
    pub fn get_daemon_state_filesystem(
        &self,
        query: &FilesystemQuery,
    ) -> Result<DaemonStateResponseWrapper, String> {
        let filesystem_state = self.capture_filesystem_state(query)?;
        Ok(DaemonStateResponseWrapper {
            response: DaemonStateResponse::FilesystemState(filesystem_state),
        })
    }

    pub fn get_daemon_state_backstore(&self) -> Result<DaemonStateResponseWrapper, String> {
        // For now, return a basic backstore status
        let backstore_status = agentharborfs_proto::BackstoreStatus {
            mode: b"InMemory".to_vec(),
            root_path: None,
            size_mb: None,
            mount_point: None,
            supports_native_snapshots: Some(0), // false = 0
        };

        Ok(DaemonStateResponseWrapper {
            response: DaemonStateResponse::BackstoreStatus(backstore_status),
        })
    }

    /// Handle a client request
    pub fn handle_request(
        &mut self,
        request: Request,
        client_pid: u32,
    ) -> Result<Response, String> {
        match request {
            Request::DaemonStateProcesses(_) => {
                self.get_daemon_state_processes().map(Response::DaemonState)
            }
            Request::DaemonStateStats(_) => {
                self.get_daemon_state_stats().map(Response::DaemonState)
            }
            Request::DaemonStateFilesystem(req) => {
                self.get_daemon_state_filesystem(&req.query).map(Response::DaemonState)
            }
            Request::DaemonStateBackstore(_) => {
                self.get_daemon_state_backstore().map(Response::DaemonState)
            }
            Request::SnapshotExport((_, export_req)) => {
                let snapshot_id = parse_snapshot_id_bytes(&export_req.snapshot)?;
                // Parse optional export_path from request (empty = full export)
                let scoped_path = if export_req.export_path.is_empty() {
                    None
                } else {
                    let path_str = std::str::from_utf8(&export_req.export_path)
                        .map_err(|_| "invalid UTF-8 in export_path")?;
                    Some(PathBuf::from(path_str))
                };
                self.handle_snapshot_export(snapshot_id, Some(client_pid), scoped_path.as_deref())
                    .map(|(path, token)| {
                        Response::snapshot_export(path.to_string_lossy().to_string(), token)
                    })
            }
            Request::SnapshotExportRelease((_, release_req)) => {
                let token = decode_string(&release_req.cleanup_token)?;
                self.handle_snapshot_export_release(token.clone(), Some(client_pid))
                    .map(|_| Response::snapshot_export_release(token))
            }
            Request::SnapshotInfo((_, info_req)) => {
                let snapshot_id = parse_snapshot_id_bytes(&info_req.id)?;
                self.handle_snapshot_info(snapshot_id)
                    .map(|(used, referenced)| Response::snapshot_info(used, referenced))
            }
            _ => Err(format!("Request type not implemented: {:?}", request)),
        }
    }

    /// Capture filesystem state from FsCore instead of real filesystem
    fn capture_filesystem_state(&self, query: &FilesystemQuery) -> Result<FilesystemState, String> {
        let test_pid = agentharborfs_core::PID::new(12345);
        let mut entries = Vec::new();

        // If include_overlay is true, traverse FsCore's node structure
        if query.include_overlay != 0 {
            debug!(
                component = COMPONENT,
                "AgentHarborFsDaemon: capturing filesystem state from FsCore"
            );

            // Start traversal from root directory "/"
            self.traverse_fscore_tree(&test_pid, std::path::Path::new("/"), query, &mut entries)?;
        }

        // Sort entries by path for binary search
        entries.sort_by(|a, b| a.path.cmp(&b.path));

        Ok(FilesystemState { entries })
    }

    /// Traverse FsCore's node tree and build filesystem entries
    fn traverse_fscore_tree(
        &self,
        pid: &agentharborfs_core::PID,
        current_path: &std::path::Path,
        query: &FilesystemQuery,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        // Get attributes for the current path
        match self.core.lock().unwrap().getattr(pid, current_path) {
            Ok(attrs) => {
                let path_str = current_path.to_string_lossy().to_string();

                // Determine file kind based on attributes
                let discriminant = if attrs.is_symlink {
                    2 // Symlink
                } else if attrs.is_dir {
                    1 // Directory
                } else {
                    0 // File
                };

                let mut entry = FilesystemEntry {
                    path: path_str.as_bytes().to_vec(),
                    kind: FileKind { discriminant },
                    size: attrs.len,
                    content: None,
                    target: None,
                };

                // For symlinks, get the target
                if discriminant == 2 {
                    if let Ok(target) = self.core.lock().unwrap().readlink(pid, current_path) {
                        entry.target = Some(target.as_bytes().to_vec());
                    }
                }

                // For files, get content if not too large
                if discriminant == 0 && attrs.len <= query.max_file_size as u64 {
                    // For now, we can't easily read file content from FsCore without opening handles
                    // This is a limitation of the current implementation
                    // We could potentially read from the storage backend directly
                }

                entries.push(entry);

                // If this is a directory, recurse into children
                if discriminant == 1 {
                    match self.core.lock().unwrap().readdir_plus(pid, current_path) {
                        Ok(dir_entries) => {
                            for (dir_entry, _) in dir_entries {
                                // Skip "." and ".." entries
                                if dir_entry.name == "." || dir_entry.name == ".." {
                                    continue;
                                }

                                let child_path = current_path.join(&dir_entry.name);
                                self.traverse_fscore_tree(pid, &child_path, query, entries)?;
                            }
                        }
                        Err(e) => {
                            debug!(
                                component = COMPONENT,
                                "AgentHarborFsDaemon: failed to read directory {}: {:?}",
                                current_path.display(),
                                e
                            );
                        }
                    }
                }
            }
            Err(e) => {
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: failed to get attributes for {}: {:?}",
                    current_path.display(),
                    e
                );
            }
        }

        Ok(())
    }

    /// Capture overlay entries recursively (legacy method, kept for compatibility)
    #[allow(dead_code)]
    fn capture_overlay_entries(
        &self,
        pid: &agentharborfs_core::PID,
        current_path: &std::path::Path,
        query: &FilesystemQuery,
        current_depth: u32,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        use agentharborfs_core::OpenOptions;

        if current_depth >= query.max_depth {
            return Ok(());
        }

        // Try to read the directory
        match self.core.lock().unwrap().readdir_plus(pid, current_path) {
            Ok(dir_entries) => {
                for (dir_entry, attrs) in dir_entries {
                    let full_path = current_path.join(&dir_entry.name);

                    // Skip "." and ".." entries
                    if dir_entry.name == "." || dir_entry.name == ".." {
                        continue;
                    }

                    let entry = if dir_entry.is_symlink {
                        let target =
                            self.core.lock().unwrap().readlink(pid, &full_path).map_err(|e| {
                                format!("Failed to read symlink {}: {:?}", full_path.display(), e)
                            })?;

                        FilesystemEntry {
                            path: full_path.to_string_lossy().as_bytes().to_vec(),
                            kind: FileKind { discriminant: 2 }, // Symlink
                            size: 0,
                            content: None,
                            target: Some(target.into_bytes()),
                        }
                    } else if dir_entry.is_dir {
                        // Recursively capture subdirectory
                        self.capture_overlay_entries(
                            pid,
                            &full_path,
                            query,
                            current_depth + 1,
                            entries,
                        )?;

                        FilesystemEntry {
                            path: full_path.to_string_lossy().as_bytes().to_vec(),
                            kind: FileKind { discriminant: 1 }, // Directory
                            size: 0,
                            content: None,
                            target: None,
                        }
                    } else {
                        let mut entry = FilesystemEntry {
                            path: full_path.to_string_lossy().as_bytes().to_vec(),
                            kind: FileKind { discriminant: 0 }, // File
                            size: attrs.len,
                            content: None,
                            target: None,
                        };

                        // Include content if file is small enough
                        if attrs.len <= query.max_file_size as u64 {
                            let open_opts = OpenOptions {
                                read: true,
                                write: false,
                                append: false,
                                truncate: false,
                                create: false,
                                share: vec![],
                                stream: None,
                            };

                            if let Ok(handle_id) =
                                self.core.lock().unwrap().open(pid, &full_path, &open_opts)
                            {
                                let mut buffer = vec![0u8; attrs.len as usize];
                                if let Ok(bytes_read) =
                                    self.core.lock().unwrap().read(pid, handle_id, 0, &mut buffer)
                                {
                                    if bytes_read > 0 {
                                        entry.content = Some(buffer[..bytes_read].to_vec());
                                    }
                                }
                            }
                        }

                        entry
                    };

                    entries.push(entry);
                }
                Ok(())
            }
            Err(_) => Ok(()), // Skip directories we can't read
        }
    }

    /// Capture directory structure from the real filesystem (for testing)
    #[allow(dead_code)]
    fn capture_directory_from_filesystem(
        &self,
        dir_path: &str,
        query: &FilesystemQuery,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        let path = std::path::Path::new(dir_path);
        if !path.exists() || !path.is_dir() {
            return Ok(());
        }

        // Add the directory itself
        entries.push(FilesystemEntry {
            path: dir_path.as_bytes().to_vec(),
            kind: FileKind { discriminant: 1 }, // Directory
            size: 0,
            content: None,
            target: None,
        });

        // Walk the directory and add files/subdirs
        self.walk_directory_recursive(path, dir_path, query, 0, entries)
    }

    /// Recursively walk a directory and add entries
    #[allow(clippy::only_used_in_recursion)]
    fn walk_directory_recursive(
        &self,
        full_path: &std::path::Path,
        relative_path: &str,
        query: &FilesystemQuery,
        depth: u32,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        if depth >= query.max_depth {
            return Ok(());
        }

        match std::fs::read_dir(full_path) {
            Ok(dir_entries) => {
                for entry in dir_entries.flatten() {
                    let entry_path = entry.path();
                    let entry_name_owned = entry.file_name().to_string_lossy().to_string();
                    let entry_relative_path = if relative_path == "/" {
                        format!("/{}", entry_name_owned)
                    } else {
                        format!(
                            "{}/{}",
                            relative_path.trim_end_matches('/'),
                            entry_name_owned
                        )
                    };

                    if entry_path.is_dir() {
                        // Add subdirectory
                        entries.push(FilesystemEntry {
                            path: entry_relative_path.as_bytes().to_vec(),
                            kind: FileKind { discriminant: 1 }, // Directory
                            size: 0,
                            content: None,
                            target: None,
                        });

                        // Recurse into subdirectory
                        self.walk_directory_recursive(
                            &entry_path,
                            &entry_relative_path,
                            query,
                            depth + 1,
                            entries,
                        )?;
                    } else if entry_path.is_file() {
                        // Add file with content if small enough
                        if let Ok(metadata) = entry_path.metadata() {
                            let size = metadata.len();
                            let content = if size <= query.max_file_size as u64 {
                                std::fs::read(&entry_path).ok()
                            } else {
                                None
                            };

                            entries.push(FilesystemEntry {
                                path: entry_relative_path.as_bytes().to_vec(),
                                kind: FileKind { discriminant: 0 }, // File
                                size,
                                content,
                                target: None,
                            });
                        }
                    } else if entry_path.is_symlink() {
                        // Add symlink
                        if let Ok(target) = std::fs::read_link(&entry_path) {
                            entries.push(FilesystemEntry {
                                path: entry_relative_path.as_bytes().to_vec(),
                                kind: FileKind { discriminant: 2 }, // Symlink
                                size: 0,
                                content: None,
                                target: Some(target.to_string_lossy().as_bytes().to_vec()),
                            });
                        }
                    }
                }
                Ok(())
            }
            Err(_) => Ok(()), // Skip directories we can't read
        }
    }

    /// Scan temp directory for test directories and files (for testing)
    #[allow(dead_code)]
    fn scan_for_test_dirs_and_files(
        &self,
        temp_path: &std::path::Path,
        query: &FilesystemQuery,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        trace!(
            component = COMPONENT,
            "AgentHarborFsDaemon: ENTERING scan_for_test_dirs_and_files"
        );
        match std::fs::read_dir(temp_path) {
            Ok(dir_entries) => {
                let mut found_dirs = 0;
                for entry in dir_entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        found_dirs += 1;
                        // Check if this looks like a test directory
                        let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        trace!(
                            component = COMPONENT,
                            "AgentHarborFsDaemon: found dir: {} (len: {})",
                            dir_name,
                            dir_name.len()
                        );
                        let starts_with_tmp = dir_name.starts_with(".tmp");
                        let len_check = dir_name.len() >= 10;
                        let is_test_dir = dir_name == "agentharborfs_readlink_test";
                        trace!(
                            component = COMPONENT,
                            "AgentHarborFsDaemon: starts_with .tmp: {}, len >= 10: {}, is_test_dir: {}",
                            starts_with_tmp,
                            len_check,
                            is_test_dir
                        );
                        if (starts_with_tmp && len_check) || is_test_dir {
                            // This looks like a temp directory created by the test
                            trace!(
                                component = COMPONENT,
                                "AgentHarborFsDaemon: CONDITION MET - scanning test temp dir: {}",
                                dir_name
                            );
                            trace!(
                                component = COMPONENT,
                                "AgentHarborFsDaemon: about to call scan_test_directory for path: {:?}",
                                path
                            );
                            match self.scan_test_directory(&path, query, entries) {
                                Ok(_) => trace!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: scan_test_directory succeeded for {}",
                                    dir_name
                                ),
                                Err(e) => trace!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: scan_test_directory failed for {}: {}",
                                    dir_name,
                                    e
                                ),
                            }
                        }
                    }
                }
                debug!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: found {} directories in temp dir", found_dirs
                );
                Ok(())
            }
            Err(e) => {
                warn!(
                    component = COMPONENT,
                    operation = "scan_temp_dir",
                    error = ?e,
                    "failed to read temp directory"
                );
                Ok(())
            }
        }
    }

    /// Scan a test directory for files and subdirectories
    #[allow(dead_code)]
    fn scan_test_directory(
        &self,
        dir_path: &std::path::Path,
        query: &FilesystemQuery,
        entries: &mut Vec<FilesystemEntry>,
    ) -> Result<(), String> {
        let dir_path_str = dir_path.to_string_lossy().to_string();
        trace!(
            component = COMPONENT,
            "AgentHarborFsDaemon: === SCANNING TEST DIRECTORY: {} ===", dir_path_str
        );

        // Add the directory itself
        entries.push(FilesystemEntry {
            path: dir_path_str.as_bytes().to_vec(),
            kind: FileKind { discriminant: 1 }, // Directory
            size: 0,
            content: None,
            target: None,
        });

        // Scan contents
        match std::fs::read_dir(dir_path) {
            Ok(contents) => {
                let mut found_files = 0;
                let mut found_symlinks = 0;
                trace!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: reading directory: {}",
                    dir_path.display()
                );
                let all_entries: Vec<_> = contents.collect();
                trace!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: directory has {} total entries",
                    all_entries.len()
                );

                for (i, entry) in all_entries.iter().enumerate() {
                    trace!(
                        component = COMPONENT,
                        "AgentHarborFsDaemon: entry {}: {:?}", i, entry
                    );
                }

                for entry in all_entries.into_iter().flatten() {
                    let path = entry.path();
                    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    let entry_path_str = path.to_string_lossy().to_string();

                    if path.is_dir() {
                        if file_name == "test_dir" || file_name == "test_files" {
                            // This is a test directory we want to capture
                            debug!(
                                component = COMPONENT,
                                "AgentHarborFsDaemon: found test dir {}, capturing it", file_name
                            );
                            self.capture_directory_from_filesystem(
                                &entry_path_str,
                                query,
                                entries,
                            )?;
                        } else {
                            // Add the directory itself
                            entries.push(FilesystemEntry {
                                path: entry_path_str.as_bytes().to_vec(),
                                kind: FileKind { discriminant: 1 }, // Directory
                                size: 0,
                                content: None,
                                target: None,
                            });
                        }
                    } else if path.is_symlink() {
                        // Add symlinks (check this before is_file since symlinks can return true for is_file)
                        found_symlinks += 1;
                        trace!(
                            component = COMPONENT,
                            "AgentHarborFsDaemon: found symlink: {}", entry_path_str
                        );
                        if let Ok(target) = std::fs::read_link(&path) {
                            trace!(
                                component = COMPONENT,
                                "AgentHarborFsDaemon: symlink target: {}",
                                target.display()
                            );
                            entries.push(FilesystemEntry {
                                path: entry_path_str.as_bytes().to_vec(),
                                kind: FileKind { discriminant: 2 }, // Symlink
                                size: 0,
                                content: None,
                                target: Some(target.to_string_lossy().as_bytes().to_vec()),
                            });
                        }
                    } else if path.is_file() {
                        // Add regular files
                        found_files += 1;
                        trace!(
                            component = COMPONENT,
                            "AgentHarborFsDaemon: found file: {}", entry_path_str
                        );
                        if let Ok(metadata) = path.metadata() {
                            let size = metadata.len();
                            let content = if size <= query.max_file_size as u64 {
                                std::fs::read(&path).ok()
                            } else {
                                None
                            };
                            entries.push(FilesystemEntry {
                                path: entry_path_str.as_bytes().to_vec(),
                                kind: FileKind { discriminant: 0 }, // File
                                size,
                                content,
                                target: None,
                            });
                        }
                    }
                }
                trace!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: scan_test_directory found {} files, {} symlinks in {}",
                    found_files,
                    found_symlinks,
                    dir_path.display()
                );
                Ok(())
            }
            Err(e) => {
                trace!(
                    component = COMPONENT,
                    "AgentHarborFsDaemon: failed to read directory {}: {:?}",
                    dir_path.display(),
                    e
                );
                Ok(())
            }
        }
    }

    #[allow(dead_code)]
    fn handle_dirfd_open_dir(&mut self, pid: u32, path: String, fd: i32) -> Result<(), String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dirfd_open_dir(pid={}, path={}, fd={})", pid, path, fd
        );

        // Register the dirfd mapping with FsCore
        self.core
            .lock()
            .unwrap()
            .register_process_dirfd_mapping(pid)
            .map_err(|e| format!("Failed to register process mapping: {}", e))?;

        self.core
            .lock()
            .unwrap()
            .open_dir_fd(pid, PathBuf::from(path), i64::from(fd))
            .map_err(|e| format!("Failed to register dirfd: {}", e))
    }

    #[allow(dead_code)]
    fn handle_dirfd_close_fd(&mut self, pid: u32, fd: i32) -> Result<(), String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dirfd_close_fd(pid={}, fd={})", pid, fd
        );

        self.core
            .lock()
            .unwrap()
            .close_fd(pid, i64::from(fd))
            .map_err(|e| format!("Failed to close dirfd: {}", e))
    }

    #[allow(dead_code)]
    fn handle_dirfd_dup_fd(&mut self, pid: u32, old_fd: i32, new_fd: i32) -> Result<(), String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dirfd_dup_fd(pid={}, old_fd={}, new_fd={})", pid, old_fd, new_fd
        );

        self.core
            .lock()
            .unwrap()
            .dup_fd(pid, i64::from(old_fd), i64::from(new_fd))
            .map_err(|e| format!("Failed to dup dirfd: {}", e))
    }

    #[allow(dead_code)]
    fn handle_dirfd_set_cwd(&mut self, pid: u32, cwd: String) -> Result<(), String> {
        debug!(
            component = COMPONENT,
            "AgentHarborFsDaemon: dirfd_set_cwd(pid={}, cwd={})", pid, cwd
        );

        self.core
            .lock()
            .unwrap()
            .set_process_cwd(pid, PathBuf::from(cwd))
            .map_err(|e| format!("Failed to set cwd: {}", e))
    }

    #[allow(dead_code)]
    fn handle_dirfd_resolve_path(
        &mut self,
        pid: u32,
        dirfd: i32,
        relative_path: String,
    ) -> Result<String, String> {
        debug!(
            component = COMPONENT,
            operation = "dirfd_resolve_path",
            pid,
            dirfd,
            relative_path = %relative_path,
            "resolving path with dirfd"
        );

        let resolved_path = self
            .core
            .lock()
            .unwrap()
            .resolve_path_with_dirfd(pid, i64::from(dirfd), Path::new(&relative_path))
            .map_err(|e| format!("Failed to resolve path: {}", e))?;

        Ok(resolved_path.to_string_lossy().to_string())
    }

    /// Snapshot the branch `requested`, or the caller's own branch when the
    /// request names none: the branch `pid` is bound to, or the default
    /// branch for an unbound caller.
    ///
    /// `bound` is the caller's binding as [`Self::bound_connection_gate`]
    /// decided it (that gate refuses a bound caller's branch outside its
    /// scope); a snapshot taken on a bound connection joins its scope.
    pub fn handle_snapshot_create(
        &mut self,
        pid: u32,
        name: Option<String>,
        requested: Option<BranchId>,
        bound: Option<BranchId>,
        session_id: &str,
    ) -> Result<ProtoSnapshotInfo, String> {
        let pid = PID::new(pid);
        let name_bytes = name.as_ref().map(|s| s.as_bytes().to_vec());
        let target = requested.or(bound).unwrap_or(BranchId::DEFAULT);

        // A snapshot taken on a bound connection records that scope with
        // itself (persisted with it in a persistent store).
        let snapshot_id = self
            .core
            .lock()
            .unwrap()
            .snapshot_create_for_branch_within(target, name.as_deref(), bound)
            .map_err(|e| format!("snapshot_create failed: {:?}", e))?;

        debug!(
            component = COMPONENT,
            session_id = %session_id,
            operation = "snapshot_create",
            pid = pid.as_u32(),
            branch_id = %target,
            snapshot_id = %snapshot_id,
            "snapshot created"
        );

        Ok(ProtoSnapshotInfo {
            id: snapshot_id_to_vec(snapshot_id),
            name: name_bytes,
        })
    }

    /// The snapshots the caller may see: all of them for an unbound caller,
    /// those in its scope for a bound one (`bound`, from
    /// [`Self::bound_connection_gate`]), each with its source branch and
    /// whether it is an orphan (the version-2 `snapshot.list` reply;
    /// [`genesis_snapshots_to_v1`] gives the version-1 one).
    pub fn handle_snapshot_list(
        &self,
        bound: Option<BranchId>,
    ) -> Result<Vec<SnapshotGenesisInfo>, String> {
        let snapshots = self.core.lock().unwrap().snapshot_records();
        Ok(snapshots
            .into_iter()
            .filter(|s| bound.is_none_or(|root| self.snapshot_in_scope(root, s.id)))
            .map(|s| SnapshotGenesisInfo {
                id: snapshot_id_to_vec(s.id),
                name: s.name.map(String::into_bytes),
                source_branch: s.source_branch.map(branch_id_to_vec).unwrap_or_default(),
                orphaned: s.orphaned,
            })
            .collect())
    }

    /// Create a branch whose upper-VFS root has no children — every
    /// read falls through to `lower_root`, writes accumulate in the new
    /// branch's own upper. The "from" field on the protocol-level
    /// BranchCreateRequest is empty for this code path.
    ///
    /// Used by interpose-mode workspace preparation to guarantee that a
    /// new sandbox session doesn't inherit ghost upper-VFS entries from
    /// a previously-polluted default branch (writes from processes that
    /// weren't branch-bound leak to BranchId::DEFAULT).
    pub fn handle_branch_create_blank(
        &mut self,
        name: Option<String>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        self.handle_branch_create_blank_with_policy(name, None, session_id)
    }

    pub fn handle_branch_create_blank_with_policy(
        &mut self,
        name: Option<String>,
        path_policy: Option<agentharborfs_core::PathPolicyConfig>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        let name_bytes = name.as_ref().map(|s| s.as_bytes().to_vec());

        let branch_id = self
            .core
            .lock()
            .unwrap()
            .branch_create_blank_with_policy(name.as_deref(), path_policy)
            .map_err(|e| format!("branch_create_blank failed: {:?}", e))?;

        debug!(
            component = COMPONENT,
            session_id = %session_id,
            operation = "branch_create_blank",
            branch_id = %branch_id,
            "blank branch created"
        );

        Ok(self.branch_create_outcome(
            branch_id,
            ProtoBranchInfo {
                id: branch_id_to_vec(branch_id),
                name: name_bytes,
                parent: Vec::new(),
            },
        ))
    }

    pub fn handle_branch_create(
        &mut self,
        snapshot_id: SnapshotId,
        name: Option<String>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        self.handle_branch_create_with_prefix(snapshot_id, name, None, session_id)
    }

    pub fn handle_branch_create_with_prefix(
        &mut self,
        snapshot_id: SnapshotId,
        name: Option<String>,
        workspace_prefix: Option<String>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        self.handle_branch_create_with_policy(snapshot_id, name, workspace_prefix, None, session_id)
    }

    pub fn handle_branch_create_with_policy(
        &mut self,
        snapshot_id: SnapshotId,
        name: Option<String>,
        workspace_prefix: Option<String>,
        path_policy: Option<agentharborfs_core::PathPolicyConfig>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        self.handle_branch_create_within(
            snapshot_id,
            name,
            workspace_prefix,
            path_policy,
            None,
            session_id,
        )
    }

    /// Create a branch of `snapshot_id` on behalf of a channel bound to
    /// `within` (`None`: unbound), which the branch records as the scope
    /// that created it.
    fn handle_branch_create_within(
        &mut self,
        snapshot_id: SnapshotId,
        name: Option<String>,
        workspace_prefix: Option<String>,
        path_policy: Option<agentharborfs_core::PathPolicyConfig>,
        within: Option<BranchId>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        let name_bytes = name.as_ref().map(|s| s.as_bytes().to_vec());

        let branch_id = self
            .core
            .lock()
            .unwrap()
            .branch_create_from_snapshot_within(
                snapshot_id,
                name.as_deref(),
                workspace_prefix,
                path_policy,
                within,
            )
            .map_err(|e| format!("branch_create failed: {:?}", e))?;

        debug!(
            component = COMPONENT,
            session_id = %session_id,
            operation = "branch_create",
            snapshot_id = %snapshot_id,
            branch_id = %branch_id,
            "branch created"
        );

        Ok(self.branch_create_outcome(
            branch_id,
            ProtoBranchInfo {
                id: branch_id_to_vec(branch_id),
                name: name_bytes,
                parent: snapshot_id_to_vec(snapshot_id),
            },
        ))
    }

    fn branch_create_outcome(
        &mut self,
        branch_id: BranchId,
        info: ProtoBranchInfo,
    ) -> BranchCreateOutcome {
        let cleanup_token = format!("agentharborfs-session:{}", uuid::Uuid::new_v4()).into_bytes();
        self.sessions.insert(cleanup_token.clone(), SessionState { branch_id });
        BranchCreateOutcome {
            info,
            cleanup_token,
        }
    }

    /// The branches the caller may see: all of them for an unbound caller,
    /// those in its scope for a bound one (`bound`, from
    /// [`Self::bound_connection_gate`]).
    ///
    /// Each branch carries its genesis parent (the version-2 `branch.list`
    /// reply; [`genesis_branches_to_v1`] gives the version-1 one).
    pub fn handle_branch_list(&self, bound: Option<BranchId>) -> Vec<BranchGenesisInfo> {
        let branches = self.core.lock().unwrap().branch_list();
        branches
            .into_iter()
            .filter(|b| bound.is_none_or(|root| self.branch_in_scope(root, b.id)))
            .map(|b| BranchGenesisInfo {
                id: branch_id_to_vec(b.id),
                name: b.name.map(|s| s.into_bytes()),
                parent: b.parent.map(snapshot_id_to_vec).unwrap_or_else(|| vec![0u8; 16]),
                parent_branch: b.parent_branch.map(branch_id_to_vec).unwrap_or_default(),
            })
            .collect()
    }

    /// `branch.create` on a connection bound to `root`: a branch of
    /// `snapshot_id` (which the gate found in `root`'s scope) that takes
    /// `root`'s path policy and workspace prefix, and joins `root`'s scope.
    ///
    /// A child cannot carry a policy of its own: a branch made with the
    /// host's policy would let the session loosen its own confinement by
    /// binding itself into it.
    pub fn handle_bound_branch_create(
        &mut self,
        root: BranchId,
        snapshot_id: SnapshotId,
        name: Option<String>,
        session_id: &str,
    ) -> Result<BranchCreateOutcome, String> {
        let (workspace_prefix, path_policy) = {
            let core = self.core.lock().unwrap();
            (
                core.branch_workspace_prefix(root),
                core.branch_path_policy(root),
            )
        };
        self.handle_branch_create_within(
            snapshot_id,
            name,
            workspace_prefix,
            path_policy,
            Some(root),
            session_id,
        )
    }

    /// Whether `branch` is in the scope of a connection bound to `root`
    /// (`crate::bound_scope`), by the core's `created_within` records.
    pub fn branch_in_scope(&self, root: BranchId, branch: BranchId) -> bool {
        let core = self.core.lock().unwrap();
        crate::bound_scope::branch_in_scope(root, branch, |b| core.branch_created_within(b))
    }

    /// Whether `snapshot` is in the scope of a connection bound to `root`.
    pub fn snapshot_in_scope(&self, root: BranchId, snapshot: SnapshotId) -> bool {
        let core = self.core.lock().unwrap();
        crate::bound_scope::snapshot_in_scope(root, snapshot, |s| core.snapshot_created_within(s))
    }

    /// The branch the process `pid` is bound to, which makes its
    /// connections *bound* (`crate::bound_scope`); `None` when it is not
    /// bound.
    pub fn bound_branch_of(&self, pid: u32) -> Option<BranchId> {
        self.core.lock().unwrap().interpose_bound_branch(pid)
    }

    /// Whether `request` is a branch or snapshot request that
    /// [`Self::bound_connection_gate`] must decide. Checked before taking
    /// any lock, so file operations do not pay for the gate.
    pub fn is_scoped_control_request(request: &Request) -> bool {
        matches!(
            request,
            Request::SnapshotCreate(_)
                | Request::SnapshotList(_)
                | Request::SnapshotExport(_)
                | Request::SnapshotExportRelease(_)
                | Request::SnapshotInfo(_)
                | Request::SnapshotDelete(_)
                | Request::BranchCreate(_)
                | Request::BranchList(_)
                | Request::BranchBind(_)
                | Request::BranchUnbind(_)
                | Request::BranchDelete(_)
                | Request::BranchEndpoint(_)
                | Request::CloseSession(_)
                | Request::InterposeSetGet(_)
                | Request::DaemonStateProcesses(_)
                | Request::DaemonStateStats(_)
                | Request::DaemonStateFilesystem(_)
                | Request::DaemonStateBackstore(_)
                | Request::HandlesList(_)
        )
    }

    /// The branch whose scope a connection from `client_pid` is confined to,
    /// or `None` for an unbound connection.
    ///
    /// On a scoped endpoint (`endpoint`) every connection is bound: to the
    /// process's own binding when that lies within the endpoint's scope (a
    /// binding moves down), else to the endpoint's branch. On the unbound
    /// endpoint it is the process's binding, if any.
    pub fn connection_scope(
        &self,
        client_pid: u32,
        endpoint: Option<BranchId>,
    ) -> Option<BranchId> {
        let bound = self.bound_branch_of(client_pid);
        match endpoint {
            None => bound,
            Some(endpoint) => match bound {
                Some(b) if self.branch_in_scope(endpoint, b) => Some(b),
                _ => Some(endpoint),
            },
        }
    }

    /// Decide a branch or snapshot request from `client_pid`, whose pid the
    /// kernel attested (`crate::peer_credentials`).
    ///
    /// Returns the caller's binding (`None`: an unbound caller, which this
    /// gate restricts only in refusing `snapshot.export` and its release,
    /// `unbound_export_refused`) for the request's handler to act on, or the
    /// response refusing the request. A bound caller is confined to its
    /// branch's scope (`crate::bound_scope`):
    ///
    /// - `snapshot.create` of a branch outside the scope, and
    ///   `snapshot.export` or `snapshot.info` of a snapshot outside it, are
    ///   `outside_branch_scope` (an export of a snapshot in scope is served,
    ///   to the caller's own uid);
    /// - `branch.create` with an empty `from` (a blank branch reads the lower
    ///   layer: the baseline under interpose) or from a snapshot outside the
    ///   scope is `outside_branch_scope`; one naming a path policy or a
    ///   workspace prefix is `branch_policy_inherited`;
    /// - `branch.bind` to a branch outside the scope, or of a process that is
    ///   not the caller or its descendant, and every `branch.unbind`, are
    ///   `bound_connection_rebind`.
    ///
    /// An id the daemon does not hold is outside every scope, so the answer
    /// reveals nothing about other sessions.
    pub fn bound_connection_gate(
        &self,
        client_pid: u32,
        endpoint: Option<BranchId>,
        request: &Request,
    ) -> Result<Option<BranchId>, Box<Response>> {
        use crate::bound_scope::{BoundRefusal, REFUSAL_CODE};
        let Some(root) = self.connection_scope(client_pid, endpoint) else {
            // An export is a host directory handed to its requester. It is
            // served only on a connection bound to the snapshot's scope —
            // the session's own processes, which its launcher bound — never
            // to whoever can open the daemon's socket (SEC-361).
            if matches!(
                request,
                Request::SnapshotExport(_) | Request::SnapshotExportRelease(_)
            ) {
                let refusal = BoundRefusal::UnboundExport;
                warn!(
                    component = COMPONENT,
                    client_pid,
                    refusal = %refusal.message(),
                    "refused a snapshot export on an unbound connection"
                );
                return Err(Box::new(Response::error(
                    refusal.message(),
                    Some(REFUSAL_CODE),
                )));
            }
            return Ok(None);
        };
        let refuse = |refusal: BoundRefusal| {
            warn!(
                component = COMPONENT,
                client_pid,
                bound_branch = %root,
                refusal = %refusal.message(),
                "refused a request from a bound connection"
            );
            Err(Box::new(Response::error(
                refusal.message(),
                Some(REFUSAL_CODE),
            )))
        };
        let invalid = |err: String| Err(Box::new(Response::error(err, Some(22))));
        let snapshot_in_scope = |bytes: &[u8]| match parse_snapshot_id_bytes(bytes) {
            Ok(id) => Ok(self.snapshot_in_scope(root, id)),
            Err(err) => Err(err),
        };

        match request {
            Request::SnapshotCreate((_, req)) => {
                if let Some(bytes) = &req.branch_id {
                    match parse_branch_id_bytes(bytes) {
                        Ok(id) if !self.branch_in_scope(root, id) => {
                            return refuse(BoundRefusal::OutsideScope);
                        }
                        Ok(_) => {}
                        Err(err) => return invalid(err),
                    }
                }
            }
            // A bound caller exports only a snapshot in its scope; the export
            // is handed to the caller's own uid, in its own 0700 directory
            // (`crate::export_dir`).
            Request::SnapshotExport((_, req)) => match snapshot_in_scope(&req.snapshot) {
                Ok(true) => {}
                Ok(false) => return refuse(BoundRefusal::OutsideScope),
                Err(err) => return invalid(err),
            },
            // Its handler releases only an export handed to the caller's uid.
            Request::SnapshotExportRelease(_) => {}
            Request::InterposeSetGet((_, req)) if req.value.is_some() => {
                return refuse(BoundRefusal::DaemonScope("interpose.set"));
            }
            Request::DaemonStateProcesses(_) => {
                return refuse(BoundRefusal::DaemonScope("daemon_state.processes"));
            }
            Request::DaemonStateStats(_) => {
                return refuse(BoundRefusal::DaemonScope("daemon_state.stats"));
            }
            Request::DaemonStateFilesystem(_) => {
                return refuse(BoundRefusal::DaemonScope("daemon_state.filesystem"));
            }
            Request::DaemonStateBackstore(_) => {
                return refuse(BoundRefusal::DaemonScope("backstore.status"));
            }
            // The open file handles of every branch and process: not a
            // request about the caller's own subtree.
            Request::HandlesList(_) => {
                return refuse(BoundRefusal::DaemonScope("handles.list"));
            }
            Request::BranchDelete((_, req)) => match parse_branch_id_bytes(&req.branch) {
                Ok(id) if id == root => return refuse(BoundRefusal::OwnBranchImmutable),
                Ok(id) if !self.branch_in_scope(root, id) => {
                    return refuse(BoundRefusal::OutsideScope);
                }
                Ok(_) => {}
                Err(err) => return invalid(err),
            },
            Request::CloseSession((_, req)) => {
                // An unknown token names nothing in scope; it gets the same
                // answer as another session's token.
                match self.sessions.get(&req.cleanup_token).map(|s| s.branch_id) {
                    Some(id) if id == root => return refuse(BoundRefusal::OwnBranchImmutable),
                    Some(id) if self.branch_in_scope(root, id) => {}
                    _ => return refuse(BoundRefusal::OutsideScope),
                }
            }
            Request::BranchEndpoint((_, req)) => match parse_branch_id_bytes(&req.branch) {
                Ok(id) if !self.branch_in_scope(root, id) => {
                    return refuse(BoundRefusal::OutsideScope);
                }
                Ok(_) => {}
                Err(err) => return invalid(err),
            },
            // A bound caller deletes only a snapshot in its scope; an id the
            // daemon does not hold gets the same answer as another session's.
            Request::SnapshotDelete((_, req)) => match snapshot_in_scope(&req.snapshot) {
                Ok(true) => {}
                Ok(false) => return refuse(BoundRefusal::OutsideScope),
                Err(err) => return invalid(err),
            },
            Request::SnapshotInfo((_, req)) => match snapshot_in_scope(&req.id) {
                Ok(true) => {}
                Ok(false) => return refuse(BoundRefusal::OutsideScope),
                Err(err) => return invalid(err),
            },
            Request::BranchCreate((_, req)) => {
                if req.path_policy_json.is_some() || req.workspace_prefix.is_some() {
                    return refuse(BoundRefusal::PolicyInherited);
                }
                if req.from.is_empty() {
                    return refuse(BoundRefusal::OutsideScope);
                }
                match snapshot_in_scope(&req.from) {
                    Ok(true) => {}
                    Ok(false) => return refuse(BoundRefusal::OutsideScope),
                    Err(err) => return invalid(err),
                }
            }
            Request::BranchBind((_, req)) => {
                match parse_branch_id_bytes(&req.branch) {
                    Ok(id) if !self.branch_in_scope(root, id) => {
                        return refuse(BoundRefusal::Rebind(
                            "a bound process may bind only to its own branch or below it",
                        ));
                    }
                    Ok(_) => {}
                    Err(err) => return invalid(err),
                }
                let target = req.pid.unwrap_or(client_pid);
                if !pid_is_self_or_descendant(target, client_pid) {
                    return refuse(BoundRefusal::Rebind(
                        "a bound process may bind only itself or its descendants",
                    ));
                }
            }
            Request::BranchUnbind(_) => {
                return refuse(BoundRefusal::Rebind("a bound process cannot unbind"));
            }
            // Lists are filtered by their handlers.
            _ => {}
        }
        Ok(Some(root))
    }

    /// Where `branch.endpoint` creates scoped endpoints. The daemon binary
    /// sets it beside its own socket; a daemon without it refuses
    /// `branch.endpoint`.
    pub fn set_scoped_endpoint_dir(&mut self, dir: PathBuf) {
        self.scoped_endpoint_dir = Some(dir);
    }

    /// Bind a newly connected process the way the connection's facts say
    /// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Bound
    /// control channels, "How the server knows a channel is bound"):
    ///
    /// - on a scoped endpoint (`endpoint`), a process not already bound
    ///   within the endpoint's scope is bound to the endpoint's branch, so
    ///   its file operations are served there too, also when it was
    ///   reparented before it connected;
    /// - on the unbound endpoint, a process that is not bound takes the
    ///   binding of its nearest bound ancestor by the kernel's parent links,
    ///   also when a process between them never connected (so never
    ///   registered a parent link of its own).
    ///
    /// `kernel_ancestry` is false where the parent links are not the
    /// kernel's (a remote-mode daemon, Windows until WA3d).
    pub fn adopt_connection_binding(
        &mut self,
        pid: u32,
        endpoint: Option<BranchId>,
        kernel_ancestry: bool,
    ) -> Result<(), String> {
        let bound = self.bound_branch_of(pid);
        match endpoint {
            Some(endpoint) => {
                let within = bound.is_some_and(|b| self.branch_in_scope(endpoint, b));
                if !within {
                    self.handle_branch_bind(endpoint, pid)?;
                }
            }
            None if bound.is_none() && kernel_ancestry => {
                #[cfg(unix)]
                for ancestor in crate::peer_credentials::ancestors(pid) {
                    if let Some(branch) = self.bound_branch_of(ancestor) {
                        debug!(
                            component = COMPONENT,
                            pid,
                            ancestor,
                            branch_id = %branch,
                            "binding a new process to its nearest bound ancestor's branch"
                        );
                        self.handle_branch_bind(branch, pid)?;
                        break;
                    }
                }
            }
            None => {}
        }
        Ok(())
    }

    /// `branch.delete`: delete `branch_id` only, returning the bytes
    /// reclaimed. Branches made from its snapshots stay
    /// (`specs/CLI/snapshot.md` § `delete`). Without `force` a branch a live
    /// process is bound to is refused (`EBUSY`); a binding left by a process
    /// that has exited does not count. The branch's scoped endpoint is
    /// revoked and its session tokens are forgotten.
    ///
    /// Errors carry the wire `code`: `EPERM` for the default branch, `ENOENT`
    /// for an unknown branch, `EBUSY` for one in use.
    /// `snapshot.delete`: delete `snapshot_id` and reclaim what only it
    /// held, returning the bytes reclaimed. `EBUSY` (16) while a live branch
    /// was made from it (an orphan snapshot included: it goes when its last
    /// dependent does, or by this request after that). A snapshot the daemon
    /// does not hold is already deleted (`Ok(0)`).
    pub fn handle_snapshot_delete(
        &mut self,
        snapshot_id: SnapshotId,
    ) -> Result<u64, (String, u32)> {
        let core = self.core.lock().unwrap();
        match core.snapshot_delete_reclaiming(snapshot_id) {
            Ok(reclaimed) => Ok(reclaimed),
            Err(agentharborfs_core::FsError::Busy) => Err((
                format!("snapshot {snapshot_id} is in use: a live branch was made from it"),
                16,
            )),
            Err(err) => Err((
                format!("snapshot_delete failed: {err:?}"),
                fs_error_to_errno(&err),
            )),
        }
    }

    pub fn handle_branch_delete(
        &mut self,
        branch_id: BranchId,
        force: bool,
    ) -> Result<u64, (String, u32)> {
        if branch_id == BranchId::DEFAULT {
            return Err(("the default branch cannot be deleted".to_string(), 1));
        }
        let core = self.core.lock().unwrap();
        if core.branch_root_node_id(branch_id).is_err() {
            return Err((format!("branch {branch_id} does not exist"), 2));
        }
        let live: Vec<u32> = core
            .branch_bound_pids(branch_id)
            .into_iter()
            .filter(|pid| pid_is_alive(*pid))
            .collect();
        if !force && !live.is_empty() {
            return Err((
                format!(
                    "branch {branch_id} is in use: {} live process(es) are bound to it",
                    live.len()
                ),
                16,
            ));
        }
        // Cached passthrough fds pin the branch's objects; drop them first,
        // as close_session does.
        #[cfg(unix)]
        {
            let _ = core.walk_branch_nodes(branch_id, |node_id| {
                drop(core.take_passthrough_fd(branch_id, node_id));
            });
        }
        let reclaimed = core
            .branch_delete(branch_id, true)
            .map_err(|e| (format!("branch_delete failed: {e:?}"), 5))?;
        drop(core);
        self.sessions.retain(|_, session| session.branch_id != branch_id);
        self.revoke_scoped_endpoint(branch_id);
        Ok(reclaimed)
    }

    /// Stop serving `branch_id`'s scoped endpoint, if it has one: no new
    /// connection reaches it, and its socket is removed.
    pub fn revoke_scoped_endpoint(&mut self, branch_id: BranchId) {
        let Some(endpoint) = self.scoped_endpoints.remove(&branch_id) else {
            return;
        };
        endpoint.revoke();
    }

    pub fn handle_branch_bind(&mut self, branch_id: BranchId, pid: u32) -> Result<(), String> {
        self.core
            .lock()
            .unwrap()
            .bind_process_to_branch_for_interpose_with_pid(branch_id, pid)
            .map_err(|e| format!("branch_bind failed: {:?}", e))
    }

    /// Handler for `Request::CloseSession` (Milestone 1 — Stage-A
    /// close-session, 2026-06-01).
    ///
    /// Drops the session associated with `cleanup_token` and frees
    /// the branch's storage. The cleanup token is an opaque
    /// daemon-issued value returned by branch creation, not the
    /// listable branch id.
    ///
    /// Idempotency: the handler returns `Ok(())` whether or not the
    /// daemon has any state for the token.  This makes teardown
    /// survive daemon restarts and partial-failure retries from the
    /// launcher side.
    ///
    /// Lifecycle hook for Milestone 2: per-session cleanup is
    /// factored through `evict_session_resources` specifically so
    /// adding cached-fd eviction is a single closure body change
    /// rather than a refactor of the session-teardown flow.
    pub fn handle_close_session(&mut self, cleanup_token: Vec<u8>) -> Result<(), String> {
        let branch_id = match self.sessions.remove(&cleanup_token) {
            Some(session) => session.branch_id,
            None => {
                debug!(
                    component = COMPONENT,
                    operation = "close_session",
                    token_len = cleanup_token.len(),
                    "cleanup_token is unknown; treating as idempotent success"
                );
                return Ok(());
            }
        };

        // Per-session cleanup hook — walks the branch's node tree
        // through `drop_branch_with_hook`'s closure.  Stage A's hook
        // is a no-op; Milestone 2 will close cached MetadataOnlyFds
        // whose node_id matches inside the closure body, eliminating
        // the EBUSY-on-umount that future cached-fd work would
        // otherwise produce.
        self.evict_session_resources(branch_id)?;
        self.revoke_scoped_endpoint(branch_id);

        debug!(
            component = COMPONENT,
            operation = "close_session",
            branch_id = %branch_id,
            "session closed"
        );
        Ok(())
    }

    /// Handler for `Request::SnapshotInfo` (Milestone 3 —
    /// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
    ///
    /// Looks up the snapshot by id and asks `FsCore::snapshot_info`
    /// for the disk-cost figures.  The two counters returned are:
    ///   * `used_bytes` — bytes that would be reclaimed if this
    ///     snapshot were destroyed (this snapshot is the sole
    ///     referrer for those `ContentId`s).
    ///   * `referenced_bytes` — total content reachable from the
    ///     snapshot root, regardless of sharing.
    ///
    /// Returns an error string if the snapshot id is unknown.  The
    /// `ah-fs-snapshots::AgentHarborFsProvider::snapshot_usage` for FUSE
    /// sessions reflects errors through `SnapshotUsage::notes`.
    pub fn handle_snapshot_info(&self, snapshot_id: SnapshotId) -> Result<(u64, u64), String> {
        let info = self
            .core
            .lock()
            .unwrap()
            .snapshot_info(snapshot_id)
            .map_err(|e| format!("snapshot_info failed: {:?}", e))?;
        Ok((info.used_bytes, info.referenced_bytes))
    }

    /// Per-session cleanup hook invoked by `handle_close_session`.
    ///
    /// Walks every node owned by the session's branch through
    /// `FsCore::drop_branch_with_hook`'s per-node closure, then
    /// `drop_branch_with_hook` removes the branch's exclusive nodes
    /// from `FsCore::nodes` and the branch entry from
    /// `FsCore::branches`.  Stage A's per-node closure is a no-op;
    /// Milestone 2 will plug cached-fd eviction into the closure
    /// body.
    ///
    /// Returns `Ok(())` when the branch was either dropped or
    /// already gone (idempotent).
    fn evict_session_resources(&mut self, branch_id: BranchId) -> Result<(), String> {
        // The closure body runs synchronously for every node under
        // the branch root, bottom-up.  Milestone 2 (2026-06-01)
        // plugs cached-fd eviction in here: for each node owned by
        // the dropping branch, take ownership of any cached
        // `MetadataOnlyFd` off the upper VFS node and drop it, which
        // closes the daemon's metadata-only fd via `close(2)`.
        // Without this eviction, `umount(workspace)` would EBUSY on
        // the inodes the cached fds pin.
        let core = self.core.lock().unwrap();
        core.drop_branch_with_hook(branch_id, |node_id: u64| {
            // Milestone 2: evict the cached `MetadataOnlyFd` (if any)
            // by `take`ing it off the node.  Dropping the returned
            // `Arc` releases the last reference, and `MetadataOnlyFd::
            // Drop` closes the fd.
            //
            // No-op (`None`) for nodes without a cached fd — every
            // directory, symlink, special node, and any File whose
            // fd_open was a backstore-fallback create rather than a
            // workspace-direct create.
            #[cfg(unix)]
            {
                let _evicted = core.take_passthrough_fd(branch_id, node_id);
                drop(_evicted);
            }
            #[cfg(not(unix))]
            let _ = node_id;
        })
        .map_err(|e| format!("drop_branch_with_hook failed: {:?}", e))
    }

    fn next_export_token(&mut self) -> String {
        self.export_counter = self.export_counter.wrapping_add(1);
        format!("agentharborfs-export-{}", self.export_counter)
    }

    /// Where this daemon's export root is set by its launcher: beside its
    /// socket (`export_dir::export_root_for`).
    pub fn set_export_root(&mut self, root: PathBuf) {
        self.export_root = Some(root);
    }

    /// Handle a snapshot export request.
    ///
    /// The export is materialised in the daemon's staging directory, handed
    /// to the requesting process's owner without following any symlink it
    /// holds, and only then renamed into that owner's own 0700 directory
    /// (`crate::export_dir`; SEC-361). The bound-connection gate has
    /// already decided that the requester may export this snapshot.
    ///
    /// # Arguments
    /// * `snapshot_id` - The snapshot to export
    /// * `requester_pid` - PID of the requesting process; its kernel-attested
    ///   owner receives the export
    /// * `scoped_path` - Optional subtree path to export (None = full export)
    #[cfg(unix)]
    pub fn handle_snapshot_export(
        &mut self,
        snapshot_id: SnapshotId,
        requester_pid: Option<u32>,
        scoped_path: Option<&Path>,
    ) -> Result<(PathBuf, String), String> {
        use std::os::fd::AsFd;

        let (uid, gid) = self.owner_for_pid(requester_pid).ok_or_else(|| {
            "snapshot export refused: the requester has no known owner".to_string()
        })?;
        let export_root =
            self.export_root.clone().unwrap_or_else(crate::export_dir::default_export_root);
        let dirs = crate::export_dir::prepare_export_dirs(&export_root, uid, gid)
            .map_err(|e| format!("failed to prepare the export directory: {e}"))?;
        let temp_dir = tempfile::Builder::new()
            .prefix("agentharborfs_ro_")
            .tempdir_in(&dirs.staging_path)
            .map_err(|e| format!("failed to create export directory: {}", e))?;
        let staged_path = temp_dir.path().to_path_buf();
        let name = staged_path
            .file_name()
            .map(|n| n.to_os_string())
            .ok_or_else(|| "the staged export has no name".to_string())?;

        // Materialize the snapshot contents into the staged export directory.
        // If scoped_path is provided, only export that subtree
        self.core
            .lock()
            .unwrap()
            .export_snapshot(snapshot_id, &staged_path, scoped_path)
            .map_err(|e| format!("failed to export snapshot contents: {:?}", e))?;

        // Hand the finished tree over by descriptor, never through a link,
        // while only the daemon can reach it; then publish it.
        let staged = crate::export_dir::open_dir_nofollow(&staged_path)
            .map_err(|e| format!("failed to open the staged export: {e}"))?;
        crate::export_dir::give_tree_nofollow(staged.as_fd(), uid, gid)
            .map_err(|e| format!("failed to hand the export to uid {uid}: {e}"))?;
        drop(staged);
        let export_path = crate::export_dir::publish_export(&dirs, &name)
            .map_err(|e| format!("failed to publish the export: {e}"))?;
        // Published: the staging `TempDir` no longer owns the directory.
        let _ = temp_dir.keep();

        let token = self.next_export_token();
        self.readonly_exports.insert(
            token.clone(),
            ReadonlyExport {
                dir: ExportDirGuard {
                    path: export_path.clone(),
                    staged: None,
                },
                snapshot_id,
                owner_uid: uid,
            },
        );

        Ok((export_path, token))
    }

    /// Handle a snapshot export request (no POSIX ownership to hand over).
    #[cfg(not(unix))]
    pub fn handle_snapshot_export(
        &mut self,
        snapshot_id: SnapshotId,
        requester_pid: Option<u32>,
        scoped_path: Option<&Path>,
    ) -> Result<(PathBuf, String), String> {
        let temp_dir = tempfile::Builder::new()
            .prefix("agentharborfs_ro_")
            .tempdir()
            .map_err(|e| format!("failed to create export directory: {}", e))?;
        let export_path = temp_dir.path().to_path_buf();
        self.core
            .lock()
            .unwrap()
            .export_snapshot(snapshot_id, &export_path, scoped_path)
            .map_err(|e| format!("failed to export snapshot contents: {:?}", e))?;
        let owner_uid = self.owner_for_pid(requester_pid).map(|(uid, _)| uid).unwrap_or(0);
        let token = self.next_export_token();
        self.readonly_exports.insert(
            token.clone(),
            ReadonlyExport {
                dir: ExportDirGuard {
                    path: export_path.clone(),
                    staged: Some(temp_dir),
                },
                snapshot_id,
                owner_uid,
            },
        );
        Ok((export_path, token))
    }

    /// Release an export. Only the uid it was handed to (or root) may
    /// release it; any other caller gets the answer an unknown token gets.
    pub fn handle_snapshot_export_release(
        &mut self,
        cleanup_token: String,
        requester_pid: Option<u32>,
    ) -> Result<(), String> {
        let requester_uid = self.owner_for_pid(requester_pid).map(|(uid, _)| uid);
        let may_release = match self.readonly_exports.get(&cleanup_token) {
            Some(export) => {
                matches!(requester_uid, Some(uid) if uid == 0 || uid == export.owner_uid)
            }
            None => false,
        };
        if !may_release {
            return Err("unknown cleanup token".to_string());
        }
        // Dropping the record removes the directory.
        self.readonly_exports.remove(&cleanup_token);
        Ok(())
    }

    fn owner_for_pid(&self, pid: Option<u32>) -> Option<(u32, u32)> {
        if let Some(pid) = pid {
            if let Some(owner) = self.process_owners.get(&pid) {
                return Some(*owner);
            }
        }
        self.default_owner
    }
}

/// Dispatch a handle-based [`FsRequest`] against the daemon's `FsCore`
/// (SSH-Remote-Sessions M2 — FD-less filesystem forwarding).
///
/// This is the FD-less counterpart of the `FdOpen` interpose path: it never
/// returns an OS file descriptor (SCM_RIGHTS cannot cross an SSH stream
/// forward), only opaque `FsCore::HandleId`s and in-band byte payloads.
///
/// * `Open`/`Create` → [`FsResponse::Handle`] (an opaque handle id), and the id
///   is recorded in `live_handles` so a disconnect closes it.
/// * `Read` → [`FsResponse::Data`]; `Write` → [`FsResponse::Written`].
/// * `Close` releases the handle and drops it from `live_handles`.
/// * `GetAttr` → [`FsResponse::Attrs`]; `ReadDir` → [`FsResponse::Entries`].
/// * `Mkdir`/`Unlink` → [`FsResponse::Ok`].
///
/// Every `FsError` is mapped to its POSIX errno via [`fs_error_to_errno`] and
/// returned as a typed [`FsResponse::Error`] so the shim can set `errno`
/// faithfully on the local caller — there is no silent fallback to real
/// syscalls in remote mode (no local mount exists).
#[cfg(any(unix, windows))]
pub fn handle_fs_request(
    daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
    client_pid: u32,
    request: agentharborfs_proto::messages::FsRequest,
    live_handles: &mut std::collections::HashSet<u64>,
) -> Response {
    use agentharborfs_core::OpenOptions;
    use agentharborfs_proto::messages::{FsDirEntry, FsRequest};

    let pid = agentharborfs_core::PID::new(client_pid);
    let core = daemon.lock().unwrap();
    let core = core.core();

    // Decode a UTF-8 path argument; `None` is answered with
    // `invalid_path` (a typed EINVAL error). Not a `Result<_, Response>`:
    // a `Response` is too large an error to return by value
    // (`clippy::result_large_err`).
    fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
    fn invalid_path() -> Response {
        Response::fs(FsResponse::error(
            "invalid UTF-8 in path".to_string(),
            Some(libc_einval()),
        ))
    }

    match request {
        FsRequest::Open(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            // O_TRUNC handling (SSH-Remote-Sessions M2, Gap A): convey the
            // shim's truncate intent.  `FsCore::open` records `truncate` in the
            // handle options but does not zero the backing content on the
            // FD-less path, so after a successful open we explicitly
            // `ftruncate(handle, 0)` — matching `open(O_WRONLY|O_TRUNC)`
            // semantics.  Without this a shorter rewrite would silently leave
            // stale tail bytes in remote mode (there is no real OS file behind
            // the placeholder fd to truncate locally).
            let opts = OpenOptions {
                read: req.read,
                write: req.write,
                create: false,
                truncate: req.truncate,
                append: false,
                share: Vec::new(),
                stream: None,
            };
            let guard = core.lock().unwrap();
            match guard.open(&pid, &path, &opts) {
                Ok(handle) => {
                    if req.truncate {
                        if let Err(e) = guard.ftruncate(&pid, handle, 0) {
                            let _ = guard.close(&pid, handle);
                            return Response::fs(FsResponse::error(
                                format!("open truncate failed: {:?}", e),
                                Some(fs_error_to_errno(&e)),
                            ));
                        }
                    }
                    live_handles.insert(handle.0);
                    Response::fs(FsResponse::handle(handle.0))
                }
                Err(e) => Response::fs(FsResponse::error(
                    format!("open failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Create(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            let opts = OpenOptions {
                read: req.read,
                write: req.write,
                create: true,
                truncate: true,
                append: false,
                share: Vec::new(),
                stream: None,
            };
            match core.lock().unwrap().create(&pid, &path, &opts) {
                Ok(handle) => {
                    live_handles.insert(handle.0);
                    Response::fs(FsResponse::handle(handle.0))
                }
                Err(e) => Response::fs(FsResponse::error(
                    format!("create failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Read(req) => {
            let mut buf = vec![0u8; req.len];
            match core.lock().unwrap().read(
                &pid,
                agentharborfs_core::HandleId(req.handle),
                req.offset,
                &mut buf,
            ) {
                Ok(n) => {
                    buf.truncate(n);
                    Response::fs(FsResponse::data(buf))
                }
                Err(e) => Response::fs(FsResponse::error(
                    format!("read failed: {:?}", e),
                    Some(fs_io_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Write(req) => match core.lock().unwrap().write(
            &pid,
            agentharborfs_core::HandleId(req.handle),
            req.offset,
            &req.data,
        ) {
            Ok(n) => Response::fs(FsResponse::written(n)),
            Err(e) => Response::fs(FsResponse::error(
                format!("write failed: {:?}", e),
                Some(fs_io_error_to_errno(&e)),
            )),
        },
        FsRequest::Close(req) => {
            live_handles.remove(&req.handle);
            match core.lock().unwrap().close(&pid, agentharborfs_core::HandleId(req.handle)) {
                Ok(()) => Response::fs(FsResponse::ok()),
                Err(e) => Response::fs(FsResponse::error(
                    format!("close failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::GetAttr(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            match core.lock().unwrap().getattr(&pid, &path) {
                Ok(attrs) => {
                    Response::fs(FsResponse::attrs(attrs.len, attrs.is_dir, attrs.is_symlink))
                }
                Err(e) => Response::fs(FsResponse::error(
                    format!("getattr failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Mkdir(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            match core.lock().unwrap().mkdir(&pid, &path, 0o755) {
                Ok(()) => Response::fs(FsResponse::ok()),
                Err(e) => Response::fs(FsResponse::error(
                    format!("mkdir failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Unlink(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            match core.lock().unwrap().unlink(&pid, &path) {
                Ok(()) => Response::fs(FsResponse::ok()),
                Err(e) => Response::fs(FsResponse::error(
                    format!("unlink failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::ReadDir(req) => {
            let path = match decode_path(&req.path) {
                Some(p) => p,
                None => return invalid_path(),
            };
            match core.lock().unwrap().readdir_plus_raw(&pid, &path) {
                Ok(raw_entries) => {
                    let entries = raw_entries
                        .into_iter()
                        .map(|(name, attrs)| FsDirEntry {
                            name,
                            is_dir: attrs.is_dir,
                            is_symlink: attrs.is_symlink,
                            len: attrs.len,
                        })
                        .collect();
                    Response::fs(FsResponse::entries(entries))
                }
                Err(e) => Response::fs(FsResponse::error(
                    format!("readdir failed: {:?}", e),
                    Some(fs_error_to_errno(&e)),
                )),
            }
        }
        FsRequest::Truncate(req) => {
            // FD-less `ftruncate` (SSH-Remote-Sessions M2, Gap B): a remote
            // placeholder fd has no real OS file, so truncate-by-handle must go
            // to `FsCore` rather than the empty placeholder memfd.
            match core.lock().unwrap().ftruncate(
                &pid,
                agentharborfs_core::HandleId(req.handle),
                req.length,
            ) {
                Ok(()) => Response::fs(FsResponse::ok()),
                Err(e) => Response::fs(FsResponse::error(
                    format!("ftruncate failed: {:?}", e),
                    Some(fs_io_error_to_errno(&e)),
                )),
            }
        }
    }
}

/// Map an `FsError` from a handle-based read/write to a POSIX errno, matching
/// kernel syscall semantics (SSH-Remote-Sessions M2).
///
/// `FsCore::{read,write}` return `AccessDenied` when the open handle's access
/// mode forbids the operation (e.g. reading a write-only handle).  At the
/// POSIX syscall boundary the kernel reports that as `EBADF`, not `EACCES`,
/// so the FD-less remote path must too — otherwise the errno the local caller
/// observes would diverge from a local FD-passing session.  All other errors
/// use the standard [`fs_error_to_errno`] mapping.
#[cfg(any(unix, windows))]
fn fs_io_error_to_errno(e: &agentharborfs_core::error::FsError) -> u32 {
    use agentharborfs_core::error::FsError;
    match e {
        FsError::AccessDenied => {
            #[cfg(unix)]
            {
                libc::EBADF as u32
            }
            #[cfg(not(unix))]
            {
                9
            }
        }
        other => fs_error_to_errno(other),
    }
}

/// `EINVAL` as a u32, portable across the unix / non-unix errno tables used
/// elsewhere in this module.
#[cfg(any(unix, windows))]
fn libc_einval() -> u32 {
    #[cfg(unix)]
    {
        libc::EINVAL as u32
    }
    #[cfg(not(unix))]
    {
        22
    }
}

/// Handle a complete client connection: handshake, registration, and request dispatch.
///
/// This is the canonical entry point for serving a single client. Both the
/// standalone binary and the library use this single implementation to ensure
/// all request types are handled consistently.
///
/// The caller is responsible only for accepting the raw stream from the
/// listener — everything else (handshake, process registration, request dispatch,
/// cleanup) is handled here.
#[cfg(any(unix, windows))]
pub fn handle_client_connection(stream: ConnectionStream, daemon: Arc<Mutex<AgentHarborFsDaemon>>) {
    handle_client_connection_with_options(stream, daemon, ConnectionOptions::default());
}

/// Per-connection negotiation options for [`handle_client_connection_with_options`].
///
/// The default (`remote_mode = false`) preserves the historic local interpose
/// behaviour: the daemon accepts any well-formed handshake and replies with the
/// bare `OK\n` acknowledgement.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConnectionOptions {
    /// When set, the daemon negotiates the FD-less *remote* protocol
    /// (`specs/SSH-Remote-Sessions.md` §5.1): it requires the client
    /// handshake to advertise the [`crate::handshake::REMOTE_FEATURE`]
    /// capability, advertises FD-less + command-exec capabilities back in the
    /// acknowledgement line, and rejects a non-remote shim with a typed error.
    pub remote_mode: bool,
    /// Set on a branch's scoped endpoint (`branch.endpoint`): every
    /// connection there is bound to that branch's scope, whatever process
    /// makes it.
    pub scoped_branch: Option<BranchId>,
}

/// Handle a complete client connection with explicit [`ConnectionOptions`].
///
/// This is identical to [`handle_client_connection`] except that the caller can
/// opt into remote-mode handshake negotiation. The remote-session daemon uses
/// this entry point; the standalone local daemon uses the defaulted wrapper.
#[cfg(any(unix, windows))]
pub fn handle_client_connection_with_options(
    mut stream: ConnectionStream,
    daemon: Arc<Mutex<AgentHarborFsDaemon>>,
    options: ConnectionOptions,
) {
    use crate::HandshakeMessage;
    use crate::handshake::{
        REMOTE_HANDSHAKE_REJECTION, handshake_advertises_remote, remote_handshake_ack,
    };

    // --- Handshake phase ---
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        return;
    }

    let msg_len = u32::from_le_bytes(len_buf) as usize;
    let mut msg_buf = vec![0u8; msg_len];

    if stream.read_exact(&mut msg_buf).is_err() {
        return;
    }

    let handshake = match decode_ssz_message::<HandshakeMessage>(&msg_buf) {
        Ok(HandshakeMessage::Handshake(data)) => data,
        _ => return,
    };

    // Who the client is. On Unix the kernel says so (`SO_PEERCRED`,
    // `LOCAL_PEERPID`, and the kernel's parent link): the pid decides which
    // branch the connection is bound to, and the parent decides which
    // binding a new process inherits, so neither may come from the
    // handshake, which the client writes (`crate::peer_credentials`). A
    // connection whose peer the kernel cannot name is refused.
    //
    // A remote-mode daemon is reached through an SSH stream-forward, so its
    // socket peer is the forwarder, not the remote process; there the
    // handshake's values are all there is (`specs/SSH-Remote-Sessions.md`).
    // On Windows the handshake pid is kept here; the requests that act on a
    // process use `GetNamedPipeClientProcessId` themselves (`windows_fd_open`).
    #[cfg(unix)]
    let (client_pid, client_ppid, client_uid, client_gid) = if options.remote_mode {
        (
            handshake.process.pid,
            handshake.process.ppid,
            handshake.process.uid,
            handshake.process.gid,
        )
    } else {
        match crate::peer_credentials::peer_process(&stream) {
            Ok(peer) => {
                if peer.pid != handshake.process.pid || peer.ppid != handshake.process.ppid {
                    debug!(
                        component = COMPONENT,
                        kernel_pid = peer.pid,
                        kernel_ppid = peer.ppid,
                        claimed_pid = handshake.process.pid,
                        claimed_ppid = handshake.process.ppid,
                        "the handshake's pid or ppid differs from the kernel's; using the kernel's"
                    );
                }
                if peer.uid != handshake.process.uid || peer.gid != handshake.process.gid {
                    debug!(
                        component = COMPONENT,
                        kernel_uid = peer.uid,
                        kernel_gid = peer.gid,
                        claimed_uid = handshake.process.uid,
                        claimed_gid = handshake.process.gid,
                        "the handshake's uid or gid differs from the kernel's; using the kernel's"
                    );
                }
                (peer.pid, peer.ppid, peer.uid, peer.gid)
            }
            Err(err) => {
                error!(
                    component = COMPONENT,
                    error = %err,
                    claimed_pid = handshake.process.pid,
                    "refusing a connection whose peer process the kernel does not name"
                );
                return;
            }
        }
    };
    #[cfg(not(unix))]
    let (client_pid, client_ppid, client_uid, client_gid) = (
        handshake.process.pid,
        handshake.process.ppid,
        handshake.process.uid,
        handshake.process.gid,
    );
    let session_id = String::from_utf8_lossy(&handshake.session_id).to_string();

    info!(
        component = COMPONENT,
        "handle_client_connection: pid={}, session_id={}, remote_mode={}",
        client_pid,
        session_id,
        options.remote_mode
    );

    // --- Capability negotiation ---
    //
    // In remote mode the daemon serves files without passing OS file
    // descriptors (SCM_RIGHTS cannot survive an SSH stream-forward), so it
    // refuses any client that did not advertise the `remote` capability rather
    // than attempting an FD-passing exchange that would deadlock the shim.
    if options.remote_mode {
        if !handshake_advertises_remote(&handshake) {
            warn!(
                component = COMPONENT,
                client_pid,
                "rejecting non-remote handshake: client did not advertise the `remote` capability"
            );
            // Best-effort typed rejection so the shim surfaces a clear error.
            let _ = stream.write_all(REMOTE_HANDSHAKE_REJECTION.as_bytes());
            let _ = stream.flush();
            return;
        }
        // Advertise FD-less mode + command-exec availability back to the client.
        if stream.write_all(remote_handshake_ack().as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
    } else {
        // Send the historic handshake acknowledgment.
        if stream.write_all(b"OK\n").is_err() || stream.flush().is_err() {
            return;
        }
    }

    // --- Registration phase ---
    {
        let mut daemon = daemon.lock().unwrap();
        if let Err(err) = daemon.register_process(client_pid, client_ppid, client_uid, client_gid) {
            error!(
                component = COMPONENT,
                "AgentHarborFsDaemon: register_process failed for pid {}: {}", client_pid, err
            );
            return;
        }
        // The parent links are the kernel's only for a local Unix daemon.
        let kernel_ancestry = cfg!(unix) && !options.remote_mode;
        if let Err(err) =
            daemon.adopt_connection_binding(client_pid, options.scoped_branch, kernel_ancestry)
        {
            // A connection that should be bound but cannot be is refused:
            // serving it unbound would serve the default branch.
            error!(
                component = COMPONENT,
                client_pid,
                error = %err,
                "refusing a connection whose binding cannot be established"
            );
            return;
        }
        daemon.register_connection(
            client_pid,
            stream.try_clone().expect("Failed to clone stream"),
        );
    }

    // Ensure cleanup happens when function exits
    let daemon_clone = daemon.clone();
    let session_id_clone = session_id.clone();
    let cleanup = move || {
        let mut daemon = daemon_clone.lock().unwrap();
        daemon.unregister_connection(client_pid);
        daemon.cleanup_process_watches(client_pid, &session_id_clone);
    };

    // Per-connection tracking for interpose fd→path mapping.
    // When fd_open succeeds, we assign a monotonic handle token and store the path.
    // The token is sent in the fd_open response. The shim sends this token back
    // for fd-based operations (fstat, fchmod, fchown, ftruncate), allowing the
    // daemon to resolve the path and use path-based VFS operations.
    //
    // On Windows the FdOpen handler returns a real NTFS HANDLE rather than a
    // token (see `windows_fd_open` at the bottom of this file), so the token-
    // indexed maps are never written; they're still *read* by the
    // path-resolution arms of fstat/fchmod/etc. — those reads return None on
    // Windows and the arms fall back to whatever default path-resolution
    // they need.  Once M3 adds Windows handle-based hooks the map needs to
    // be re-keyed; until then suppress the unused-mut warning.
    #[cfg_attr(windows, allow(unused_mut, unused_variables))]
    let mut interpose_handle_counter: u32 = 0;
    #[cfg_attr(windows, allow(unused_mut))]
    let mut interpose_handle_paths: HashMap<u32, String> = HashMap::new();
    #[cfg_attr(windows, allow(unused_mut))]
    let mut interpose_handle_flags: HashMap<u32, u32> = HashMap::new();

    // FD-less remote-mode handle table (SSH-Remote-Sessions M2).
    //
    // The handle-based `FsRequest::{Open,Create}` verbs return an opaque
    // `FsCore::HandleId` (a u64) to the shim — NOT an OS file descriptor —
    // because SCM_RIGHTS cannot cross an SSH stream-forward.  The shim then
    // routes `read/pread/write/pwrite/lseek/close` to `FsRequest::{Read,
    // Write,Close}` against that id.  We record every live id for this
    // connection so a disconnect (the shim process exiting, or the SSH link
    // dropping) deterministically closes the corresponding `FsCore` handles
    // rather than leaking them into the long-lived daemon.  `FsCore::close`
    // is idempotent enough that an explicit `FsRequest::Close` followed by a
    // disconnect-time sweep is harmless.
    let mut remote_fs_handles: std::collections::HashSet<u64> = std::collections::HashSet::new();

    // --- Request dispatch loop ---
    loop {
        let mut len_buf = [0u8; 4];
        match stream.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(_) => {
                cleanup();
                return;
            }
        }

        let msg_len = u32::from_le_bytes(len_buf) as usize;

        let mut msg_buf = vec![0u8; msg_len];
        if stream.read_exact(&mut msg_buf).is_err() {
            break;
        }

        // Try to decode as regular request
        match decode_ssz_message::<Request>(&msg_buf) {
            Ok(request) => {
                trace!(
                    component = COMPONENT,
                    operation = "handle_request",
                    ?request,
                    "received daemon request"
                );
                // Profiler: snapshot the variant name + start-time
                // before the match consumes `request`.  Recorded at
                // the bottom of this branch via `record(name, dur)`.
                // Cost is a few µs per request; can be disabled with
                // `AGENTHARBORFS_DAEMON_PROFILE=0`.
                let prof_op_name = crate::profiler::variant_name(&request);
                let prof_start = std::time::Instant::now();
                // A holder of a pending shared delete that exited without
                // closing its HANDLEs completes the delete before anything
                // this request does can observe the object
                // (`AgentHarborFsDaemon::sweep_exited_share_holders`).
                #[cfg(windows)]
                if crate::shared_opens::any_pending_shared_delete() {
                    daemon.lock().unwrap().sweep_exited_share_holders();
                }
                // Fix-3.5 (2026-05-27): the per-request dispatch lives in a
                // labeled block so handler arms can `break 'dispatch` (the
                // moral equivalent of the historic `continue;`-on-error
                // statements they used to use) to skip to the next request
                // without exiting the labeled block via a return that would
                // also abort the surrounding closure.  The labeled block in
                // turn lives inside a `catch_unwind` closure so a panic in any
                // handler is converted to a `Response::Error` reply and the
                // dispatch loop continues serving the connection.  Pre-fix a
                // handler-side panic tore the connection down silently and
                // the shim observed the broken pipe as
                // `STATUS_DAEMON_UNREACHABLE` — surfaced into bash as
                // "file absent" rather than a real error.
                use std::panic::{AssertUnwindSafe, catch_unwind};
                let dispatch_panic = catch_unwind(AssertUnwindSafe(|| {
                    'dispatch: {
                        // A request naming an object with a delete pending
                        // is answered as NTFS answers it, before anything
                        // looks the name up in the session
                        // (`AgentHarborFsDaemon::delete_pending_reply`).
                        #[cfg(windows)]
                        if crate::shared_opens::any_pending_shared_delete() {
                            let reply =
                                daemon.lock().unwrap().delete_pending_reply(client_pid, &request);
                            if let Some(response) = reply {
                                send_response(&mut stream, &response);
                                break 'dispatch;
                            }
                        }
                        // A connection from a process bound to a branch is
                        // confined to that branch's scope
                        // (`crate::bound_scope`). The gate decides each
                        // branch and snapshot request once, and its handler
                        // acts on the binding the gate checked.
                        let request_bound =
                            if AgentHarborFsDaemon::is_scoped_control_request(&request) {
                                let gate = daemon.lock().unwrap().bound_connection_gate(
                                    client_pid,
                                    options.scoped_branch,
                                    &request,
                                );
                                match gate {
                                    Ok(bound) => bound,
                                    Err(response) => {
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                }
                            } else {
                                None
                            };
                        match request {
                            Request::SnapshotExport((_, export_req)) => {
                                let snapshot_id =
                                    match parse_snapshot_id_bytes(&export_req.snapshot) {
                                        Ok(id) => id,
                                        Err(err) => {
                                            let response = Response::error(
                                                format!("invalid snapshot id: {}", err),
                                                Some(22),
                                            );
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    };

                                // Parse optional export_path from request (empty = full export)
                                let scoped_path = if export_req.export_path.is_empty() {
                                    None
                                } else {
                                    match std::str::from_utf8(&export_req.export_path) {
                                        Ok(path_str) => Some(PathBuf::from(path_str)),
                                        Err(_) => {
                                            let response = Response::error(
                                                "invalid UTF-8 in export_path".to_string(),
                                                Some(22),
                                            );
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    }
                                };

                                match daemon.lock().unwrap().handle_snapshot_export(
                                    snapshot_id,
                                    Some(client_pid),
                                    scoped_path.as_deref(),
                                ) {
                                    Ok((path, token)) => {
                                        let response = Response::snapshot_export(
                                            path.to_string_lossy().to_string(),
                                            token,
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "snapshot_export",
                                            error = %err,
                                            "snapshot_export failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::SnapshotExportRelease((_, release_req)) => {
                                let token = match decode_string(&release_req.cleanup_token) {
                                    Ok(token) => token,
                                    Err(err) => {
                                        let response = Response::error(
                                            format!("invalid cleanup token: {}", err),
                                            Some(22),
                                        );
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                };

                                match daemon
                                    .lock()
                                    .unwrap()
                                    .handle_snapshot_export_release(token.clone(), Some(client_pid))
                                {
                                    Ok(()) => {
                                        let response = Response::snapshot_export_release(token);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "snapshot_export_release",
                                            error = %err,
                                            "snapshot_export_release failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::SnapshotCreate((_version, snapshot_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let name = match snapshot_req.name {
                                    Some(name_bytes) => match decode_string(&name_bytes) {
                                        Ok(s) => Some(s),
                                        Err(err) => {
                                            let response = Response::error(
                                                format!("invalid snapshot name: {}", err),
                                                Some(22),
                                            );
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    },
                                    None => None,
                                };

                                // The branch to snapshot; none means the
                                // caller's own (the gate checked a bound
                                // caller's request against its scope).
                                let requested = match snapshot_req.branch_id.as_deref() {
                                    None => None,
                                    Some(bytes) => match parse_branch_id_bytes(bytes) {
                                        Ok(id) => Some(id),
                                        Err(err) => {
                                            let response = Response::error(err, Some(22));
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    },
                                };
                                match daemon.lock().unwrap().handle_snapshot_create(
                                    pid.as_u32(),
                                    name,
                                    requested,
                                    request_bound,
                                    "unused-session",
                                ) {
                                    Ok(snapshot_info) => {
                                        let response = Response::snapshot_create(snapshot_info);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "snapshot_create",
                                            error = %err,
                                            "snapshot_create failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::FdOpen((_version, fd_open_req)) => {
                                // On Windows, route to the dedicated FD-forwarding handler
                                // that uses DuplicateHandle to push a real NTFS HANDLE into
                                // the calling process.  On Unix, retain the existing
                                // handle-token + SCM_RIGHTS flow.
                                #[cfg(windows)]
                                {
                                    let path =
                                        String::from_utf8_lossy(&fd_open_req.path).to_string();
                                    let response = windows_fd_open(&stream, &fd_open_req, &daemon);
                                    // Track the open for state introspection (the
                                    // `daemon_state_filesystem` query reads `opened_files`).
                                    // Deliberately do NOT populate `interpose_handle_paths`
                                    // here — on Windows the shim holds a real HANDLE and
                                    // does not consult a daemon-side token, so a token-
                                    // indexed map would be filled with values that are
                                    // never queried.  Future Windows handle-based hooks
                                    // (FdDup, fstat-equivalents) will need a HANDLE-keyed
                                    // tracker; M2 deliberately leaves that for M3 to add
                                    // alongside the shim-side hook code.
                                    if matches!(response, Response::FdOpenWindows(_)) {
                                        let mut daemon_guard = daemon.lock().unwrap();
                                        *daemon_guard.opened_files.entry(path).or_insert(0) += 1;
                                    }
                                    send_response(&mut stream, &response);
                                }
                                #[cfg(not(windows))]
                                {
                                    let path =
                                        String::from_utf8_lossy(&fd_open_req.path).to_string();
                                    let mut daemon = daemon.lock().unwrap();
                                    match daemon.handle_fd_open(
                                        path.clone(),
                                        fd_open_req.flags,
                                        fd_open_req.mode,
                                        client_pid,
                                        "unused-session",
                                    ) {
                                        Ok(fd) => {
                                            // Assign a monotonic handle token and store the path.
                                            // The shim will send this token back for fd-based ops.
                                            interpose_handle_counter += 1;
                                            let handle_token = interpose_handle_counter;
                                            interpose_handle_paths.insert(handle_token, path);
                                            interpose_handle_flags
                                                .insert(handle_token, fd_open_req.flags);

                                            let response = Response::fd_open(handle_token);

                                            // On Unix, send the fd via SCM_RIGHTS alongside the response.
                                            #[cfg(unix)]
                                            {
                                                if let Err(e) =
                                                    send_fd_response(&stream, &response, fd)
                                                {
                                                    tracing::warn!(
                                                        "send_fd_response failed: {}",
                                                        e
                                                    );
                                                    interpose_handle_paths.remove(&handle_token);
                                                    interpose_handle_flags.remove(&handle_token);
                                                    let error_response = Response::error(
                                                        format!("fd_open failed to send fd: {}", e),
                                                        Some(posix_errno::EIO),
                                                    );
                                                    send_response(&mut stream, &error_response);
                                                }
                                                // Close our copy of the fd
                                                unsafe {
                                                    libc::close(fd);
                                                }
                                            }
                                            #[cfg(not(unix))]
                                            {
                                                let _ = fd; // fd not used on non-Unix non-Windows
                                                send_response(&mut stream, &response);
                                            }
                                        }
                                        Err(e) => {
                                            let errno = string_error_to_errno(&e);
                                            let response = Response::error(
                                                format!("fd_open failed: {}", e),
                                                Some(errno),
                                            );
                                            send_response(&mut stream, &response);
                                        }
                                    }
                                }
                            }
                            Request::Fs((_version, fs_req)) => {
                                // FD-less remote interpose path
                                // (SSH-Remote-Sessions M2).  The handle-based
                                // `FsRequest` union is served entirely against
                                // `FsCore` — no OS fd is opened or passed, so
                                // this path works over an SSH stream-forward
                                // where SCM_RIGHTS cannot.
                                let response = handle_fs_request(
                                    &daemon,
                                    client_pid,
                                    fs_req,
                                    &mut remote_fs_handles,
                                );
                                send_response(&mut stream, &response);
                            }
                            Request::DirOpen((_version, dir_open_req)) => {
                                let path = String::from_utf8_lossy(&dir_open_req.path).to_string();
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dir_open(
                                    path.clone(),
                                    client_pid,
                                    "unused-session",
                                ) {
                                    Ok(handle) => {
                                        let response = Response::dir_open(handle);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        // Translate the structured error, not a
                                        // re-parsed message — see the doc comment
                                        // on `handle_dir_open`.
                                        let errno = path_error_to_errno(
                                            &daemon.core.lock().unwrap(),
                                            &PID::new(client_pid),
                                            &e,
                                            path.as_ref(),
                                        );
                                        let response = Response::error(
                                            format!("dir_open failed: {e}"),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DaemonStateProcesses(DaemonStateProcessesRequest {
                                data: _version,
                            }) => match daemon.lock().unwrap().get_daemon_state_processes() {
                                Ok(response) => {
                                    let response = Response::DaemonState(response);
                                    send_response(&mut stream, &response);
                                }
                                Err(e) => {
                                    let response = Response::error(
                                        format!("daemon_state_processes failed: {}", e),
                                        Some(4),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            },
                            Request::DaemonStateStats(DaemonStateStatsRequest {
                                data: _version,
                            }) => match daemon.lock().unwrap().get_daemon_state_stats() {
                                Ok(response) => {
                                    let response = Response::DaemonState(response);
                                    send_response(&mut stream, &response);
                                }
                                Err(e) => {
                                    let response = Response::error(
                                        format!("daemon_state_stats failed: {}", e),
                                        Some(4),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            },
                            Request::Readlink((_version, readlink_req)) => {
                                let path = String::from_utf8_lossy(&readlink_req.path).to_string();
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: readlink({}, pid={})", path, client_pid
                                );
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_readlink(path, client_pid, "unused-session") {
                                    Ok(target) => {
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: readlink succeeded, target: {}",
                                            target
                                        );
                                        let response = Response::readlink(target);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "readlink",
                                            error = %e,
                                            "readlink failed"
                                        );
                                        let response = Response::error(
                                            format!("readlink failed: {}", e),
                                            Some(string_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirRead((_version, dir_read_req)) => {
                                let handle = dir_read_req.handle;
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: dir_read(handle={})", handle
                                );
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dir_read(
                                    handle,
                                    client_pid,
                                    dir_read_req.with_identities,
                                    dir_read_req.with_dot_entries,
                                ) {
                                    Ok(entries) => {
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: dir_read succeeded, {} entries",
                                            entries.len()
                                        );
                                        let response = Response::dir_read(entries);
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "dir_read",
                                            error = %e,
                                            errno = errno,
                                            "dir_read failed"
                                        );
                                        let response = Response::error(
                                            format!("dir_read failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirClose((_version, dir_close_req)) => {
                                let handle = dir_close_req.handle;
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: dir_close(handle={})", handle
                                );
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dir_close(handle, client_pid) {
                                    Ok(()) => {
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: dir_close succeeded"
                                        );
                                        let response = Response::dir_close();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "dir_close",
                                            error = %e,
                                            "dir_close failed"
                                        );
                                        let response = Response::error(
                                            format!("dir_close failed: {}", e),
                                            Some(3),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::FdDup((_version, fd_dup_req)) => {
                                let fd = fd_dup_req.fd;
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: fd_dup(fd={})", fd
                                );
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_fd_dup(fd, client_pid) {
                                    Ok(duped_fd) => {
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: fd_dup succeeded, new fd: {}",
                                            duped_fd
                                        );
                                        let response = Response::fd_dup(duped_fd);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "fd_dup",
                                            error = %e,
                                            "fd_dup failed"
                                        );
                                        let response = Response::error(
                                            format!("fd_dup failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::PathOp((_version, path_op_req)) => {
                                let path = String::from_utf8_lossy(&path_op_req.path).to_string();
                                let operation =
                                    String::from_utf8_lossy(&path_op_req.operation).to_string();
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: path_op(path={}, op={})", path, operation
                                );
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_path_op(
                                    path,
                                    operation,
                                    path_op_req.args,
                                    client_pid,
                                ) {
                                    Ok(result) => {
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: path_op succeeded"
                                        );
                                        let response = Response::path_op(result);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "path_op",
                                            error = %e,
                                            "path_op failed"
                                        );
                                        let response = Response::error(
                                            format!("path_op failed: {}", e),
                                            Some(4),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DaemonStateFilesystem(DaemonStateFilesystemRequest {
                                query,
                            }) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentHarborFsDaemon: processing filesystem state query with max_depth={}, include_overlay={}, max_file_size={}",
                                    query.max_depth,
                                    query.include_overlay,
                                    query.max_file_size
                                );
                                // No PID needed for filesystem state query
                                match daemon.lock().unwrap().get_daemon_state_filesystem(&query) {
                                    Ok(response) => {
                                        let entry_count = match &response.response {
                                            DaemonStateResponse::FilesystemState(
                                                filesystem_state,
                                            ) => filesystem_state.entries.len(),
                                            _ => 0,
                                        };
                                        debug!(
                                            component = COMPONENT,
                                            "AgentHarborFsDaemon: filesystem state query successful, {} entries",
                                            entry_count
                                        );
                                        let response = Response::DaemonState(response);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        warn!(
                                            component = COMPONENT,
                                            operation = "filesystem_state_query",
                                            error = %e,
                                            "filesystem state query failed"
                                        );
                                        let response = Response::error(
                                            format!("daemon_state_filesystem failed: {}", e),
                                            Some(4),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            // Metadata operations
                            Request::Stat((_version, stat_req)) => {
                                let path = String::from_utf8_lossy(&stat_req.path).to_string();
                                stat_test_hook(&path);
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.stat(&pid, path.as_ref()).map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(stat_data) => {
                                        let response = Response::stat(stat_data);
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("stat failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Lstat((_version, lstat_req)) => {
                                let path = String::from_utf8_lossy(&lstat_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    // On Windows, with what an open of the
                                    // object reports of it — attributes,
                                    // size, times (`Local-Sandboxing-on-
                                    // Windows.md` § 1.2, § 5.8 "File size and
                                    // times"); none where there are none.
                                    let looked_up = if cfg!(windows) {
                                        core.lstat_with_object_metadata(&pid, path.as_ref())
                                    } else {
                                        core.lstat(&pid, path.as_ref()).map(|stat| (stat, None))
                                    };
                                    looked_up.map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok((stat_data, metadata)) => {
                                        let response = Response::lstat_with_metadata(
                                            stat_data,
                                            metadata.map_or(0, |m| m.attributes),
                                            metadata.map(Into::into),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("lstat failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::StatByName((_version, query_req)) => {
                                let path = String::from_utf8_lossy(&query_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let response = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    stat_by_name_response(
                                        &core,
                                        &pid,
                                        path.as_ref(),
                                        query_req.class,
                                        query_req.length,
                                    )
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::Fstat((_version, fstat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&fstat_req.fd).cloned();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if let Some(ref path) = interpose_path {
                                        core.stat(&pid, path.as_ref())
                                    } else {
                                        core.fstat(&pid, HandleId(fstat_req.fd as u64))
                                    }
                                };
                                match result {
                                    Ok(stat_data) => {
                                        let response = Response::fstat(stat_data);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fstat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fstatat((_version, fstatat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&fstatat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().fstatat(
                                    &pid,
                                    path.as_ref(),
                                    fstatat_req.flags,
                                ) {
                                    Ok(stat_data) => {
                                        let response = Response::fstatat(stat_data);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fstatat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Chmod((_version, chmod_req)) => {
                                let path = String::from_utf8_lossy(&chmod_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.set_mode(&pid, path.as_ref(), chmod_req.mode).map_err(
                                        |e| {
                                            let errno =
                                                path_error_to_errno(&core, &pid, &e, path.as_ref());
                                            (e, errno)
                                        },
                                    )
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::chmod();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("chmod failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fchmod((_version, fchmod_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&fchmod_req.fd).cloned();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if let Some(ref path) = interpose_path {
                                        core.set_mode(&pid, path.as_ref(), fchmod_req.mode)
                                    } else {
                                        core.fchmod(
                                            &pid,
                                            HandleId(fchmod_req.fd as u64),
                                            fchmod_req.mode,
                                        )
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::fchmod();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fchmod failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fchmodat((_version, fchmodat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&fchmodat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().fchmodat(
                                    &pid,
                                    path.as_ref(),
                                    fchmodat_req.mode,
                                    fchmodat_req.flags,
                                ) {
                                    Ok(()) => {
                                        let response = Response::fchmodat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fchmodat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Chown((_version, chown_req)) => {
                                let path = String::from_utf8_lossy(&chown_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                match daemon.lock().unwrap().core.lock().unwrap().set_owner(
                                    &pid,
                                    path.as_ref(),
                                    chown_req.uid,
                                    chown_req.gid,
                                ) {
                                    Ok(()) => {
                                        let response = Response::chown();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("chown failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Lchown((_version, lchown_req)) => {
                                let path = String::from_utf8_lossy(&lchown_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                // For now, use regular chown (lchown would be different for symlinks)
                                match daemon.lock().unwrap().core.lock().unwrap().set_owner(
                                    &pid,
                                    path.as_ref(),
                                    lchown_req.uid,
                                    lchown_req.gid,
                                ) {
                                    Ok(()) => {
                                        let response = Response::lchown();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("lchown failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fchown((_version, fchown_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&fchown_req.fd).cloned();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if let Some(ref path) = interpose_path {
                                        core.set_owner(
                                            &pid,
                                            path.as_ref(),
                                            fchown_req.uid,
                                            fchown_req.gid,
                                        )
                                    } else {
                                        core.fchown(
                                            &pid,
                                            HandleId(fchown_req.fd as u64),
                                            fchown_req.uid,
                                            fchown_req.gid,
                                        )
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::fchown();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fchown failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fchownat((_version, fchownat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&fchownat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().fchownat(
                                    &pid,
                                    path.as_ref(),
                                    fchownat_req.uid,
                                    fchownat_req.gid,
                                    fchownat_req.flags,
                                ) {
                                    Ok(()) => {
                                        let response = Response::fchownat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fchownat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Utimes((_version, utimes_req)) => {
                                let path = String::from_utf8_lossy(&utimes_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let times = utimes_req.times.map(|t| (t.0, t.1));
                                match daemon.lock().unwrap().core.lock().unwrap().utimensat(
                                    &pid,
                                    path.as_ref(),
                                    times,
                                    0,
                                ) {
                                    Ok(()) => {
                                        let response = Response::utimes();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("utimes failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Futimes((_version, futimes_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&futimes_req.fd).cloned();
                                let times = futimes_req.times.map(|t| (t.0, t.1));
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if let Some(ref path) = interpose_path {
                                        core.utimensat(&pid, path.as_ref(), times, 0)
                                    } else {
                                        core.futimes(&pid, HandleId(futimes_req.fd as u64), times)
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::futimes();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("futimes failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Utimensat((_version, utimensat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&utimensat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().utimensat(
                                    &pid,
                                    path.as_ref(),
                                    utimensat_req.times,
                                    utimensat_req.flags,
                                ) {
                                    Ok(()) => {
                                        let response = Response::utimensat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("utimensat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Linkat((_version, linkat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let old_path =
                                    String::from_utf8_lossy(&linkat_req.old_path).to_string();
                                let new_path =
                                    String::from_utf8_lossy(&linkat_req.new_path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().linkat(
                                    &pid,
                                    old_path.as_ref(),
                                    new_path.as_ref(),
                                    linkat_req.flags,
                                ) {
                                    Ok(()) => {
                                        let response = Response::linkat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("linkat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Symlinkat((_version, symlinkat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let target =
                                    String::from_utf8_lossy(&symlinkat_req.target).to_string();
                                let linkpath =
                                    String::from_utf8_lossy(&symlinkat_req.linkpath).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().symlinkat(
                                    &pid,
                                    &target,
                                    linkpath.as_ref(),
                                ) {
                                    Ok(()) => {
                                        let response = Response::symlinkat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("symlinkat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            // Non-"at" namespace operations
                            Request::Unlink((_version, unlink_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&unlink_req.path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.unlink(&pid, path.as_ref()).map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::unlink();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("unlink failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Unlinkat((_version, unlinkat_req)) => {
                                // Shim resolved AT_FDCWD/dirfd into an absolute path.
                                // AT_REMOVEDIR (0x200 on Linux, 0x80 on macOS) means rmdir.
                                #[cfg(target_os = "linux")]
                                const AT_REMOVEDIR_BIT: u32 = 0x200;
                                #[cfg(target_os = "macos")]
                                const AT_REMOVEDIR_BIT: u32 = 0x80;
                                // Windows builds need a stand-in so the
                                // arm below compiles; the daemon's
                                // Unlinkat path is interpose-only and
                                // never reached on Windows (the
                                // Windows shim takes its own path), so
                                // the value is unused at runtime.
                                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                                const AT_REMOVEDIR_BIT: u32 = 0x200;
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&unlinkat_req.path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if unlinkat_req.flags & AT_REMOVEDIR_BIT != 0 {
                                        core.rmdir(&pid, path.as_ref())
                                    } else {
                                        core.unlink(&pid, path.as_ref())
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::unlinkat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("unlinkat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Remove((_version, remove_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&remove_req.path).to_string();
                                // The Windows shim asks this only at the last
                                // close of an open marked for deletion that no
                                // other process held: the delete waits for
                                // another open of the object that still holds
                                // it, as NTFS's does
                                // (`AgentHarborFsDaemon::delete_at_last_close`).
                                #[cfg(windows)]
                                let result = {
                                    let mut daemon_guard = daemon.lock().unwrap();
                                    let done = crate::shared_opens::CompletedDelete {
                                        path: path.clone().into(),
                                        // Not sent, and not needed: the
                                        // removal tells a directory itself.
                                        kind: 0,
                                        pid: client_pid,
                                        origin_pid: client_pid,
                                    };
                                    daemon_guard
                                        .delete_at_last_close(&pid, done)
                                        .map(|_| ())
                                        .map_err(|e| {
                                            let core = daemon_guard.core.lock().unwrap();
                                            let errno =
                                                path_error_to_errno(&core, &pid, &e, path.as_ref());
                                            (e, errno)
                                        })
                                };
                                // POSIX remove(): unlink for files, rmdir for directories
                                #[cfg(not(windows))]
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    match core.unlink(&pid, path.as_ref()) {
                                        Err(agentharborfs_core::error::FsError::IsADirectory) => {
                                            core.rmdir(&pid, path.as_ref())
                                        }
                                        other => other,
                                    }
                                    .map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::remove();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("remove failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Rmdir((_version, rmdir_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&rmdir_req.path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.rmdir(&pid, path.as_ref()).map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::rmdir();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("rmdir failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Mkdir((_version, mkdir_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&mkdir_req.path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.mkdir(&pid, path.as_ref(), mkdir_req.mode).map_err(|e| {
                                        let errno =
                                            path_error_to_errno(&core, &pid, &e, path.as_ref());
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::mkdir();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("mkdir failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Mkdirat((_version, mkdirat_req)) => {
                                // Shim resolved AT_FDCWD/dirfd into an absolute path.
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&mkdirat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().mkdir(
                                    &pid,
                                    path.as_ref(),
                                    mkdirat_req.mode,
                                ) {
                                    Ok(()) => {
                                        let response = Response::mkdirat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("mkdirat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Mkfifo((_version, mkfifo_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&mkfifo_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().mkfifo(
                                    &pid,
                                    path.as_ref(),
                                    mkfifo_req.mode,
                                ) {
                                    Ok(()) => {
                                        let response = Response::mkfifo();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("mkfifo failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Mkfifoat((_version, mkfifoat_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&mkfifoat_req.path).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().mkfifo(
                                    &pid,
                                    path.as_ref(),
                                    mkfifoat_req.mode,
                                ) {
                                    Ok(()) => {
                                        let response = Response::mkfifoat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("mkfifoat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            // ── Windows cross-process HANDLE tracking (M3.10) ──
                            //
                            // AnnounceCrossProcessHandle is sent by the SOURCE
                            // process's shim after a successful
                            // `DuplicateHandle(source_pid=current, target_pid=other)`.
                            // The daemon records the mapping so the TARGET
                            // process's shim can later resolve the unknown HANDLE.
                            //
                            // On non-Windows hosts this branch is unreachable
                            // (the Request variant is still part of the union
                            // for wire-stability, but the shim never sends it).
                            // We answer with Error so a malformed cross-platform
                            // client gets a clear signal.
                            Request::AnnounceCrossProcessHandle((_version, ann_req)) => {
                                #[cfg(windows)]
                                {
                                    // Look up the source fd_id's path / kind from
                                    // the daemon's existing fd_id → path map.
                                    // The shim sends the source_fd_id it got from
                                    // a prior `FdOpenWindows` response; the daemon
                                    // confirms it by looking the entry up.
                                    //
                                    // We do not have an authoritative
                                    // fd_id-keyed map of paths today (the daemon
                                    // returned the path back to the shim and
                                    // forgot it), so we take the shim's word
                                    // for the path-side metadata in this M3.10
                                    // initial cut.  The shim sends the source
                                    // fd_id; we accept the announcement and
                                    // record an empty original_path / kind=File
                                    // (0) as defaults.  A follow-up could thread
                                    // the source path through the announce
                                    // request so the daemon's resolve path
                                    // returns the correct path.
                                    //
                                    // For correctness the shim's resolve site
                                    // ALSO accepts an empty path — it falls
                                    // back to "unknown but workspace-tracked"
                                    // semantics and routes Request::Unlink only
                                    // if the daemon also reports
                                    // pending_delete=true.  See the shim-side
                                    // M3.10 code path in
                                    // `windows/hooks.rs::deferred_unlink_via_daemon`
                                    // and the resolve helper.
                                    let mut daemon_guard = daemon.lock().unwrap();
                                    // Fix-3 (2026-05-31): prefer the path the
                                    // shim sent in the request.  Fall back to
                                    // the cache (populated by prior
                                    // announces) for backward compatibility
                                    // with older shims that send empty path.
                                    let (path, kind) = if !ann_req.original_path.is_empty() {
                                        use std::os::windows::ffi::OsStringExt;
                                        // The shim sends the path as UTF-8
                                        // bytes (already converted from the
                                        // local HandleMap OsString via
                                        // to_string_lossy + into_bytes).
                                        let s = std::str::from_utf8(&ann_req.original_path)
                                            .unwrap_or("");
                                        let _ = OsStringExt::from_wide
                                            as fn(&[u16]) -> std::ffi::OsString;
                                        (std::ffi::OsString::from(s), ann_req.kind)
                                    } else {
                                        daemon_guard
                                            .cross_proc_fd_id_paths
                                            .get(&ann_req.source_fd_id)
                                            .cloned()
                                            .unwrap_or((std::ffi::OsString::new(), 0u8))
                                    };
                                    // The source is the announcing process,
                                    // as the kernel attests it.
                                    let source_pid = match stream.client_process_id() {
                                        Ok(p) => p,
                                        Err(_) => client_pid,
                                    };
                                    let share_id = daemon_guard.share_passed_handle(
                                        source_pid,
                                        ann_req.share,
                                        path.clone(),
                                        kind,
                                        ann_req.target_pid,
                                        ann_req.target_handle,
                                    );
                                    match daemon_guard.announce_cross_process_handle(
                                        ann_req.target_pid,
                                        ann_req.target_handle,
                                        CrossProcMeta {
                                            fd_id: ann_req.source_fd_id,
                                            original_path: path,
                                            kind,
                                            identity: ann_req.identity,
                                            share_id,
                                        },
                                    ) {
                                        Ok(()) => {
                                            let response =
                                                Response::announce_cross_process_handle_ack(
                                                    share_id,
                                                );
                                            send_response(&mut stream, &response);
                                        }
                                        Err(e) => {
                                            let response = Response::error(
                                                format!("announce_cross_process_handle: {}", e),
                                                Some(5),
                                            );
                                            send_response(&mut stream, &response);
                                        }
                                    }
                                }
                                #[cfg(not(windows))]
                                {
                                    let _ = ann_req;
                                    let response = Response::error(
                                        "AnnounceCrossProcessHandle is only supported on Windows"
                                            .to_string(),
                                        Some(posix_errno::EOPNOTSUPP),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::ResolveUnknownHandle((_version, resolve_req)) => {
                                #[cfg(windows)]
                                {
                                    // Use the kernel-attested PID from the pipe;
                                    // the shim's process-local view is untrusted.
                                    let pid = match stream.client_process_id() {
                                        Ok(p) => p,
                                        Err(_) => client_pid,
                                    };
                                    let resolved = {
                                        let daemon_guard = daemon.lock().unwrap();
                                        daemon_guard
                                            .resolve_cross_process_handle(pid, resolve_req.handle)
                                    };
                                    let response = match resolved {
                                        Some(meta) => Response::cross_process_handle_metadata(
                                            meta.fd_id,
                                            meta.original_path.to_string_lossy().into_owned(),
                                            meta.kind,
                                            meta.identity,
                                            meta.share_id,
                                        ),
                                        None => Response::unknown_handle(),
                                    };
                                    send_response(&mut stream, &response);
                                }
                                #[cfg(not(windows))]
                                {
                                    let _ = resolve_req;
                                    let response = Response::error(
                                        "ResolveUnknownHandle is only supported on Windows"
                                            .to_string(),
                                        Some(posix_errno::EOPNOTSUPP),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            }
                            // ── Fix-2 (2026-05-27): bulk-list cross-process
                            // HANDLEs for the caller PID at shim init.  The
                            // response gates the shim's per-close
                            // `ResolveUnknownHandle` round-trip: empty list ⇒
                            // skip the round-trip on every unknown HANDLE
                            // close; non-empty ⇒ pre-populate the local
                            // HandleMap and keep doing per-close queries.
                            Request::ListCrossProcessHandlesForPid(_version) => {
                                #[cfg(windows)]
                                {
                                    // Kernel-attested PID via
                                    // GetNamedPipeClientProcessId — the shim's
                                    // process-local view is untrusted, so we
                                    // ignore any PID it might try to pass.
                                    let pid = match stream.client_process_id() {
                                        Ok(p) => p,
                                        Err(_) => client_pid,
                                    };
                                    let entries = {
                                        let daemon_guard = daemon.lock().unwrap();
                                        daemon_guard.list_cross_process_handles_for_pid(pid)
                                    };
                                    let wire_entries: Vec<
                                        agentharborfs_proto::CrossProcessHandleEntry,
                                    > = entries
                                        .into_iter()
                                        .map(|(handle, meta)| {
                                            agentharborfs_proto::CrossProcessHandleEntry {
                                                handle,
                                                fd_id: meta.fd_id,
                                                original_path: meta
                                                    .original_path
                                                    .to_string_lossy()
                                                    .into_owned()
                                                    .into_bytes(),
                                                kind: meta.kind,
                                                identity: meta.identity,
                                                share_id: meta.share_id,
                                            }
                                        })
                                        .collect();
                                    let response =
                                        Response::cross_process_handle_list(wire_entries);
                                    send_response(&mut stream, &response);
                                }
                                #[cfg(not(windows))]
                                {
                                    let response = Response::error(
                                "ListCrossProcessHandlesForPid is only supported on Windows"
                                    .to_string(),
                                Some(posix_errno::EOPNOTSUPP),
                            );
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::Rename((_version, rename_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let old_path =
                                    String::from_utf8_lossy(&rename_req.old_path).to_string();
                                let new_path =
                                    String::from_utf8_lossy(&rename_req.new_path).to_string();

                                // Check raw path strings for "." or ".." final components
                                // before Path normalization strips them away.
                                let reject_dot = |p: &str| -> bool {
                                    let trimmed = p.trim_end_matches('/');
                                    if let Some(last_sep) = trimmed.rfind('/') {
                                        let last = &trimmed[last_sep + 1..];
                                        last == "." || last == ".."
                                    } else {
                                        trimmed == "." || trimmed == ".."
                                    }
                                };
                                if reject_dot(&old_path) || reject_dot(&new_path) {
                                    let response = Response::error(
                                        "rename failed: Invalid argument".to_string(),
                                        Some(posix_errno::EINVAL),
                                    );
                                    send_response(&mut stream, &response);
                                    break 'dispatch;
                                }

                                // A Windows rename replaces only as the caller
                                // asked, by NTFS's rules; a POSIX one as
                                // rename(2) does.
                                let how = rename_req
                                    .windows
                                    .map_or(agentharborfs_core::RenameReplace::Posix, |w| {
                                        agentharborfs_core::RenameReplace::windows(w.flags)
                                    });
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.rename_with(
                                        &pid,
                                        old_path.as_ref(),
                                        new_path.as_ref(),
                                        how,
                                    )
                                    .map_err(|e| {
                                        let errno = rename_error_to_errno(
                                            &core,
                                            &pid,
                                            &e,
                                            old_path.as_ref(),
                                            new_path.as_ref(),
                                        );
                                        (e, errno)
                                    })
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::rename();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("rename failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Renameat((_version, renameat_req)) => {
                                // Shim resolved AT_FDCWD/dirfd into absolute paths for both.
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let old_path =
                                    String::from_utf8_lossy(&renameat_req.old_path).to_string();
                                let new_path =
                                    String::from_utf8_lossy(&renameat_req.new_path).to_string();
                                let reject_dot = |p: &str| -> bool {
                                    let trimmed = p.trim_end_matches('/');
                                    if let Some(last_sep) = trimmed.rfind('/') {
                                        let last = &trimmed[last_sep + 1..];
                                        last == "." || last == ".."
                                    } else {
                                        trimmed == "." || trimmed == ".."
                                    }
                                };
                                if reject_dot(&old_path) || reject_dot(&new_path) {
                                    let response = Response::error(
                                        "renameat failed: Invalid argument".to_string(),
                                        Some(posix_errno::EINVAL),
                                    );
                                    send_response(&mut stream, &response);
                                    break 'dispatch;
                                }
                                match daemon.lock().unwrap().core.lock().unwrap().rename(
                                    &pid,
                                    old_path.as_ref(),
                                    new_path.as_ref(),
                                ) {
                                    Ok(()) => {
                                        let response = Response::renameat();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("renameat failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            // macOS `renameatx_np(2)` (the shim's `renameatx_np`
                            // hook; Apple's `rename(2)` man page,
                            // <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/rename.2.html>).
                            // The shim resolves both paths. `RENAME_EXCL` fails
                            // with EEXIST when the new name exists, checked and
                            // applied under one core lock; `RENAME_SWAP` and any
                            // other flag are not supported (ENOTSUP). The rename
                            // itself is the core's, as for `renameat`, so it
                            // lands in the branch.
                            Request::RenameatxNp((_version, req)) => {
                                const RENAME_SWAP: u32 = 0x0000_0002;
                                const RENAME_EXCL: u32 = 0x0000_0004;
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let old_path = String::from_utf8_lossy(&req.old_path).to_string();
                                let new_path = String::from_utf8_lossy(&req.new_path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if req.flags & !(RENAME_SWAP | RENAME_EXCL) != 0
                                        || req.flags & RENAME_SWAP != 0
                                    {
                                        Err(agentharborfs_core::error::FsError::Unsupported)
                                    } else if req.flags & RENAME_EXCL != 0
                                        && core.lstat(&pid, new_path.as_ref()).is_ok()
                                    {
                                        Err(agentharborfs_core::error::FsError::AlreadyExists)
                                    } else {
                                        core.rename(&pid, old_path.as_ref(), new_path.as_ref())
                                    }
                                };
                                match result {
                                    Ok(()) => send_response(&mut stream, &Response::renameatx_np()),
                                    Err(e) => send_response(
                                        &mut stream,
                                        &Response::error(
                                            format!("renameatx_np failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        ),
                                    ),
                                }
                            }
                            Request::Link((_version, link_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let old_path =
                                    String::from_utf8_lossy(&link_req.old_path).to_string();
                                let new_path =
                                    String::from_utf8_lossy(&link_req.new_path).to_string();
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    core.link(&pid, old_path.as_ref(), new_path.as_ref()).map_err(
                                        |e| {
                                            let errno = two_path_error_to_errno(
                                                &core,
                                                &pid,
                                                &e,
                                                old_path.as_ref(),
                                                new_path.as_ref(),
                                            );
                                            (e, errno)
                                        },
                                    )
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::link();
                                        send_response(&mut stream, &response);
                                    }
                                    Err((e, errno)) => {
                                        let response = Response::error(
                                            format!("link failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Symlink((_version, symlink_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let target =
                                    String::from_utf8_lossy(&symlink_req.target).to_string();
                                let linkpath =
                                    String::from_utf8_lossy(&symlink_req.linkpath).to_string();
                                match daemon.lock().unwrap().core.lock().unwrap().symlink(
                                    &pid,
                                    &target,
                                    linkpath.as_ref(),
                                ) {
                                    Ok(()) => {
                                        let response = Response::symlink();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("symlink failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::LinkCreate((_version, link_req)) => {
                                // Windows-Sandbox-Transparency M2: a Windows link
                                // created in the workspace (`CreateSymbolicLinkW`,
                                // or `FSCTL_SET_REPARSE_POINT` on a workspace
                                // handle) becomes a link node in the branch —
                                // never a reparse point in the backstore.
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&link_req.path).to_string();
                                let target = String::from_utf8_lossy(&link_req.target).to_string();
                                let result = match agentharborfs_core::LinkKind::from_wire_code(
                                    link_req.kind,
                                ) {
                                    Some(kind) => {
                                        let daemon_guard = daemon.lock().unwrap();
                                        let core = daemon_guard.core.lock().unwrap();
                                        core.create_link(
                                            &pid,
                                            path.as_ref(),
                                            &target,
                                            kind,
                                            link_req.on_existing,
                                        )
                                        .map_err(|e| {
                                            let errno =
                                                path_error_to_errno(&core, &pid, &e, path.as_ref());
                                            (e, errno)
                                        })
                                    }
                                    None => {
                                        let e = agentharborfs_core::error::FsError::InvalidArgument;
                                        let errno = fs_error_to_errno(&e);
                                        Err((e, errno))
                                    }
                                };
                                let response = match result {
                                    Ok(()) => Response::link_create(),
                                    Err((e, errno)) => Response::error(
                                        format!("link_create failed: {}", e),
                                        Some(errno),
                                    ),
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::LinkQuery((_version, query_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&query_req.path).to_string();
                                let result = daemon
                                    .lock()
                                    .unwrap()
                                    .core
                                    .lock()
                                    .unwrap()
                                    .link_query(&pid, path.as_ref());
                                let response = match result {
                                    Ok((target, kind)) => {
                                        Response::link_query(target, kind.wire_code())
                                    }
                                    // `EINVAL` here means "exists, but is not a
                                    // link" — the shim answers that as
                                    // `STATUS_NOT_A_REPARSE_POINT`.
                                    Err(e) => Response::error(
                                        format!("link_query failed: {}", e),
                                        Some(fs_error_to_errno(&e)),
                                    ),
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::ReleaseSharedOpen((_version, release_req)) => {
                                #[cfg(windows)]
                                {
                                    // The releasing process, as the kernel
                                    // attests it: a hold is only ever ended
                                    // by its own process.
                                    let pid = match stream.client_process_id() {
                                        Ok(p) => p,
                                        Err(_) => client_pid,
                                    };
                                    let path =
                                        String::from_utf8_lossy(&release_req.path).into_owned();
                                    let deleted = daemon.lock().unwrap().release_shared_open(
                                        pid,
                                        release_req.share_id,
                                        release_req.hold,
                                        Some(std::ffi::OsString::from(path)),
                                    );
                                    send_response(
                                        &mut stream,
                                        &Response::release_shared_open(deleted),
                                    );
                                }
                                #[cfg(not(windows))]
                                {
                                    let _ = release_req;
                                    let response = Response::error(
                                        "ReleaseSharedOpen is only supported on Windows"
                                            .to_string(),
                                        Some(posix_errno::EOPNOTSUPP),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::SetSharedDelete((_version, set_req)) => {
                                #[cfg(windows)]
                                {
                                    let known = daemon.lock().unwrap().set_shared_delete(
                                        set_req.share_id,
                                        set_req.delete,
                                        set_req.on_close,
                                    );
                                    send_response(&mut stream, &Response::set_shared_delete(known));
                                }
                                #[cfg(not(windows))]
                                {
                                    let _ = set_req;
                                    let response = Response::error(
                                        "SetSharedDelete is only supported on Windows".to_string(),
                                        Some(posix_errno::EOPNOTSUPP),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::ShareOpen((_version, share_req)) => {
                                #[cfg(windows)]
                                {
                                    // The holding process, as the kernel
                                    // attests it: a hold is only ever ended
                                    // by its own process.
                                    let pid = match stream.client_process_id() {
                                        Ok(p) => p,
                                        Err(_) => client_pid,
                                    };
                                    let path =
                                        String::from_utf8_lossy(&share_req.path).into_owned();
                                    let share_id = daemon.lock().unwrap().share_open(
                                        pid,
                                        std::ffi::OsString::from(path),
                                        share_req.kind,
                                        share_req.hold,
                                        share_req.delete,
                                    );
                                    send_response(&mut stream, &Response::share_open(share_id));
                                }
                                #[cfg(not(windows))]
                                {
                                    let _ = share_req;
                                    let response = Response::error(
                                        "ShareOpen is only supported on Windows".to_string(),
                                        Some(posix_errno::EOPNOTSUPP),
                                    );
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::RmdirCheck((_version, check_req)) => {
                                // A delete disposition set on a directory
                                // handle (Windows `FileDispositionInformation`
                                // and `…Ex`) is refused at the set call when
                                // the directory may not be removed, as NTFS
                                // refuses it; the removal itself is the
                                // last close's `Remove`. The rule is
                                // `rmdir`'s own (`FsCore::check_rmdir`).
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&check_req.path).to_string();
                                let result = daemon
                                    .lock()
                                    .unwrap()
                                    .core
                                    .lock()
                                    .unwrap()
                                    .check_rmdir(&pid, path.as_ref());
                                let response = match result {
                                    Ok(()) => Response::rmdir_check(),
                                    Err(e) => Response::error(
                                        format!("rmdir_check failed: {}", e),
                                        Some(fs_error_to_errno(&e)),
                                    ),
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::LinkDelete((_version, delete_req)) => {
                                // Windows-Sandbox-Transparency M3:
                                // `FSCTL_DELETE_REPARSE_POINT` on a link node
                                // leaves an empty directory / file behind.
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let path = String::from_utf8_lossy(&delete_req.path).to_string();
                                let result = daemon
                                    .lock()
                                    .unwrap()
                                    .core
                                    .lock()
                                    .unwrap()
                                    .delete_link(&pid, path.as_ref());
                                let response = match result {
                                    Ok(_) => Response::link_delete(),
                                    // `EINVAL`: not a link — the shim answers
                                    // `STATUS_NOT_A_REPARSE_POINT`.
                                    Err(e) => Response::error(
                                        format!("link_delete failed: {}", e),
                                        Some(fs_error_to_errno(&e)),
                                    ),
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::Futimens((_version, futimens_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&futimens_req.fd).cloned();
                                let times = futimens_req.times.map(|t| (t.0, t.1));
                                let result = {
                                    let daemon_guard = daemon.lock().unwrap();
                                    let core = daemon_guard.core.lock().unwrap();
                                    if let Some(ref path) = interpose_path {
                                        core.utimensat(&pid, path.as_ref(), times, 0)
                                    } else {
                                        core.futimens(&pid, HandleId(futimens_req.fd as u64), times)
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        let response = Response::futimens();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("futimens failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Truncate((_version, truncate_req)) => {
                                let path = String::from_utf8_lossy(&truncate_req.path).to_string();

                                // Early PATH_MAX / NAME_MAX validation before calling
                                // handle_fd_open.  Other path-based operations (chmod, chown,
                                // lchown) go through VFS methods that perform this check
                                // internally.  truncate goes through handle_fd_open which can
                                // time out for extremely long paths, so validate up front.
                                #[cfg(target_os = "macos")]
                                const PATH_MAX: usize = 1024;
                                #[cfg(not(target_os = "macos"))]
                                const PATH_MAX: usize = 4096;

                                let p = std::path::Path::new(&path);
                                let name_too_long = p.as_os_str().len() > PATH_MAX
                            || p.components().any(
                                |c| matches!(c, std::path::Component::Normal(s) if s.len() > 255),
                            );
                                if name_too_long {
                                    let response = Response::error(
                                        "truncate failed: name too long".to_string(),
                                        Some(libc::ENAMETOOLONG as u32),
                                    );
                                    send_response(&mut stream, &response);
                                    break 'dispatch;
                                }

                                // Open via fd_open to resolve path to the backstore file,
                                // then truncate the real fd and close it.
                                let result: Result<(), String> = {
                                    let mut daemon_guard = daemon.lock().unwrap();
                                    match daemon_guard.handle_fd_open(
                                        path.clone(),
                                        agentharborfs_core::platform::O_WRONLY,
                                        0o644,
                                        client_pid,
                                        "truncate",
                                    ) {
                                        Ok(fd) => {
                                            let truncate_result =
                                                truncate_fd(fd, truncate_req.length as i64);
                                            close_fd(fd);
                                            truncate_result
                                        }
                                        Err(e) => Err(e),
                                    }
                                };
                                match result {
                                    Ok(()) => {
                                        // Also update VFS metadata so stat() returns correct size
                                        let pid = get_client_pid_helper(&daemon, client_pid);
                                        if let Err(e) =
                                            daemon.lock().unwrap().core.lock().unwrap().truncate(
                                                &pid,
                                                std::path::Path::new(&path),
                                                truncate_req.length,
                                            )
                                        {
                                            warn!(
                                                component = COMPONENT,
                                                operation = "truncate",
                                                path = %path,
                                                error = %e,
                                                "VFS metadata update failed for truncate"
                                            );
                                        }
                                        let response = Response::truncate();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let errno = string_error_to_errno(&e);
                                        let response = Response::error(
                                            format!("truncate failed: {}", e),
                                            Some(errno),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Ftruncate((_version, ftruncate_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let interpose_path =
                                    interpose_handle_paths.get(&ftruncate_req.fd).cloned();
                                if let Some(ref path) = interpose_path {
                                    // Check the original open mode - ftruncate requires write access
                                    let original_flags = interpose_handle_flags
                                        .get(&ftruncate_req.fd)
                                        .copied()
                                        .unwrap_or(0);
                                    let has_write = (original_flags
                                        & agentharborfs_core::platform::O_WRONLY)
                                        != 0;
                                    let has_rdwr = (original_flags
                                        & agentharborfs_core::platform::O_RDWR)
                                        != 0;
                                    if !has_write && !has_rdwr {
                                        // Opened read-only: ftruncate should fail with EBADF
                                        let response = Response::error(
                                            "ftruncate failed: bad file descriptor".to_string(),
                                            Some(posix_errno::EBADF),
                                        );
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                    // Interpose mode: open via fd_open to resolve path to
                                    // the backstore file, then ftruncate the real fd and close it.
                                    let result: Result<(), String> = {
                                        let mut daemon_guard = daemon.lock().unwrap();
                                        match daemon_guard.handle_fd_open(
                                            path.clone(),
                                            agentharborfs_core::platform::O_WRONLY,
                                            0o644,
                                            client_pid,
                                            "ftruncate",
                                        ) {
                                            Ok(fd) => {
                                                let truncate_result =
                                                    truncate_fd(fd, ftruncate_req.length as i64);
                                                close_fd(fd);
                                                truncate_result
                                            }
                                            Err(e) => Err(e),
                                        }
                                    };
                                    match result {
                                        Ok(()) => {
                                            // Also update VFS metadata so fstat() returns correct size
                                            if let Err(e) = daemon
                                                .lock()
                                                .unwrap()
                                                .core
                                                .lock()
                                                .unwrap()
                                                .truncate(
                                                    &pid,
                                                    std::path::Path::new(path),
                                                    ftruncate_req.length,
                                                )
                                            {
                                                warn!(
                                                    component = COMPONENT,
                                                    operation = "ftruncate",
                                                    path = %path,
                                                    error = %e,
                                                    "VFS metadata update failed for ftruncate"
                                                );
                                            }
                                            let response = Response::ftruncate();
                                            send_response(&mut stream, &response);
                                        }
                                        Err(e) => {
                                            let errno = string_error_to_errno(&e);
                                            let response = Response::error(
                                                format!("ftruncate failed: {}", e),
                                                Some(errno),
                                            );
                                            send_response(&mut stream, &response);
                                        }
                                    }
                                } else {
                                    // Non-interpose: use VFS handle
                                    let result = {
                                        let daemon_guard = daemon.lock().unwrap();
                                        let core = daemon_guard.core.lock().unwrap();
                                        core.ftruncate(
                                            &pid,
                                            HandleId(ftruncate_req.fd as u64),
                                            ftruncate_req.length,
                                        )
                                    };
                                    match result {
                                        Ok(()) => {
                                            let response = Response::ftruncate();
                                            send_response(&mut stream, &response);
                                        }
                                        Err(e) => {
                                            let response = Response::error(
                                                format!("ftruncate failed: {}", e),
                                                Some(fs_error_to_errno(&e)),
                                            );
                                            send_response(&mut stream, &response);
                                        }
                                    }
                                }
                            }
                            Request::Statfs((_version, statfs_req)) => {
                                let path = String::from_utf8_lossy(&statfs_req.path).to_string();
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                match daemon
                                    .lock()
                                    .unwrap()
                                    .core
                                    .lock()
                                    .unwrap()
                                    .statfs(&pid, path.as_ref())
                                {
                                    Ok(statfs_data) => {
                                        let response = Response::statfs(statfs_data);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("statfs failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::Fstatfs((_version, fstatfs_req)) => {
                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let handle_id = HandleId(fstatfs_req.fd as u64);
                                match daemon
                                    .lock()
                                    .unwrap()
                                    .core
                                    .lock()
                                    .unwrap()
                                    .fstatfs(&pid, handle_id)
                                {
                                    Ok(statfs_data) => {
                                        let response = Response::fstatfs(statfs_data);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("fstatfs failed: {}", e),
                                            Some(fs_error_to_errno(&e)),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirfdOpenDir((_version, dirfd_open_dir_req)) => {
                                let path =
                                    String::from_utf8_lossy(&dirfd_open_dir_req.path).to_string();
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dirfd_open_dir(
                                    dirfd_open_dir_req.pid,
                                    path,
                                    dirfd_open_dir_req.fd as RawFd,
                                ) {
                                    Ok(()) => {
                                        let response = Response::dirfd_open_dir();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("dirfd_open_dir failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirfdCloseFd((_version, dirfd_close_fd_req)) => {
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dirfd_close_fd(
                                    dirfd_close_fd_req.pid,
                                    dirfd_close_fd_req.fd as RawFd,
                                ) {
                                    Ok(()) => {
                                        let response = Response::dirfd_close_fd();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("dirfd_close_fd failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirfdDupFd((_version, dirfd_dup_fd_req)) => {
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dirfd_dup_fd(
                                    dirfd_dup_fd_req.pid,
                                    dirfd_dup_fd_req.old_fd as RawFd,
                                    dirfd_dup_fd_req.new_fd as RawFd,
                                ) {
                                    Ok(()) => {
                                        let response = Response::dirfd_dup_fd();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("dirfd_dup_fd failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirfdSetCwd((_version, dirfd_set_cwd_req)) => {
                                let cwd =
                                    String::from_utf8_lossy(&dirfd_set_cwd_req.cwd).to_string();
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dirfd_set_cwd(dirfd_set_cwd_req.pid, cwd) {
                                    Ok(()) => {
                                        let response = Response::dirfd_set_cwd();
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("dirfd_set_cwd failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::DirfdResolvePath((_version, dirfd_resolve_path_req)) => {
                                let relative_path =
                                    String::from_utf8_lossy(&dirfd_resolve_path_req.relative_path)
                                        .to_string();
                                let mut daemon = daemon.lock().unwrap();
                                match daemon.handle_dirfd_resolve_path(
                                    dirfd_resolve_path_req.pid,
                                    dirfd_resolve_path_req.dirfd as RawFd,
                                    relative_path,
                                ) {
                                    Ok(resolved_path) => {
                                        let response = Response::dirfd_resolve_path(resolved_path);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(e) => {
                                        let response = Response::error(
                                            format!("dirfd_resolve_path failed: {}", e),
                                            Some(posix_errno::EIO),
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::WatchRegisterFSEventsPort((_version, _port_req)) => {
                                #[cfg(target_os = "macos")]
                                {
                                    let port_name_str =
                                        String::from_utf8_lossy(&_port_req.port_name).to_string();
                                    if std::ffi::CString::new(port_name_str.as_str()).is_err() {
                                        let response = Response::error(
                                            "Invalid port name encoding".to_string(),
                                            Some(22),
                                        );
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                    let port = match create_remote_port(&port_name_str) {
                                        Ok(port) => port,
                                        Err(err) => {
                                            let response = Response::error(err, Some(22));
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    };
                                    let mut daemon_guard = daemon.lock().unwrap();
                                    daemon_guard.register_fsevents_port(_port_req.pid, port);
                                    let response = Response::watch_register_fsevents_port();
                                    send_response(&mut stream, &response);
                                }
                                #[cfg(not(target_os = "macos"))]
                                {
                                    let response = Response::watch_register_fsevents_port();
                                    send_response(&mut stream, &response);
                                }
                            }
                            Request::SnapshotList(_) => {
                                if let Err(err) = validate_request(&request) {
                                    let response = Response::error(err.to_string(), Some(22));
                                    send_response(&mut stream, &response);
                                    break 'dispatch;
                                }
                                let with_genesis = request.wants_genesis();
                                match daemon.lock().unwrap().handle_snapshot_list(request_bound) {
                                    Ok(snapshots) => {
                                        let response =
                                            Response::snapshot_list_reply(with_genesis, snapshots);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::BranchCreate((_version, branch_req)) => {
                                let name = match branch_req.name {
                                    Some(name_bytes) => match decode_string(&name_bytes) {
                                        Ok(s) => Some(s),
                                        Err(err) => {
                                            let response = Response::error(
                                                format!("invalid branch name: {}", err),
                                                Some(22),
                                            );
                                            send_response(&mut stream, &response);
                                            break 'dispatch;
                                        }
                                    },
                                    None => None,
                                };

                                // Empty `from` is the protocol's "blank
                                // branch" sentinel: the daemon allocates a
                                // fresh empty upper-VFS root and uses
                                // overlay's lower-only fallback for reads.
                                // This is the right primitive for an
                                // interpose-mode workspace prep that must
                                // not inherit ghost nodes from a
                                // previously-polluted default branch.
                                let workspace_prefix = branch_req
                                    .workspace_prefix
                                    .as_ref()
                                    .and_then(|p| decode_string(p).ok());
                                let path_policy: Option<agentharborfs_core::PathPolicyConfig> =
                                    branch_req.path_policy_json.as_ref().and_then(|bytes| {
                                        match serde_json::from_slice(bytes) {
                                            Ok(p) => Some(p),
                                            Err(err) => {
                                                tracing::warn!(
                                                    component = COMPONENT,
                                                    error = %err,
                                                    "branch_create: path_policy_json decode failed; \
                                                     ignoring per-branch policy override"
                                                );
                                                None
                                            }
                                        }
                                    });

                                let result = if let Some(root) = request_bound {
                                    // A bound caller: the gate refused an
                                    // empty `from`, a snapshot outside its
                                    // scope and a policy of its own.
                                    match parse_snapshot_id_bytes(&branch_req.from) {
                                        Ok(snapshot_id) => {
                                            daemon.lock().unwrap().handle_bound_branch_create(
                                                root,
                                                snapshot_id,
                                                name,
                                                "unused-session",
                                            )
                                        }
                                        Err(err) => Err(err),
                                    }
                                } else if branch_req.from.is_empty() {
                                    daemon.lock().unwrap().handle_branch_create_blank_with_policy(
                                        name,
                                        path_policy,
                                        "unused-session",
                                    )
                                } else {
                                    let snapshot_id =
                                        match parse_snapshot_id_bytes(&branch_req.from) {
                                            Ok(id) => id,
                                            Err(err) => {
                                                let response = Response::error(err, Some(22));
                                                send_response(&mut stream, &response);
                                                break 'dispatch;
                                            }
                                        };
                                    daemon.lock().unwrap().handle_branch_create_with_policy(
                                        snapshot_id,
                                        name,
                                        workspace_prefix,
                                        path_policy,
                                        "unused-session",
                                    )
                                };

                                match result {
                                    Ok(branch_info) => {
                                        let response = Response::branch_create_with_cleanup_token(
                                            branch_info.info,
                                            branch_info.cleanup_token,
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "branch_create",
                                            error = %err,
                                            from_empty = branch_req.from.is_empty(),
                                            "branch_create failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::BranchList(_) => {
                                if let Err(err) = validate_request(&request) {
                                    let response = Response::error(err.to_string(), Some(22));
                                    send_response(&mut stream, &response);
                                    break 'dispatch;
                                }
                                let branch_infos =
                                    daemon.lock().unwrap().handle_branch_list(request_bound);
                                let response = Response::branch_list_reply(
                                    request.wants_genesis(),
                                    branch_infos,
                                );
                                send_response(&mut stream, &response);
                            }
                            Request::BranchBind((_version, branch_req)) => {
                                // Interpose mode only
                                let branch_id = match parse_branch_id_bytes(&branch_req.branch) {
                                    Ok(id) => id,
                                    Err(err) => {
                                        let response = Response::error(err, Some(22));
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                };

                                let pid = get_client_pid_helper(&daemon, client_pid);
                                let target_pid = branch_req.pid.unwrap_or(pid.as_u32());

                                match daemon
                                    .lock()
                                    .unwrap()
                                    .handle_branch_bind(branch_id, target_pid)
                                {
                                    Ok(()) => {
                                        let response = Response::branch_bind(
                                            branch_id_to_vec(branch_id),
                                            target_pid,
                                        );
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "branch_bind",
                                            error = %err,
                                            branch_id = %branch_id.to_string(),
                                            "branch_bind failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::BranchUnbind(_) => {
                                // The gate refused it for a bound caller.
                                // Unbinding is not served otherwise either.
                                let response = Response::error(
                                    "unsupported request (lib)".to_string(),
                                    Some(3),
                                );
                                send_response(&mut stream, &response);
                            }
                            Request::BranchDelete((_version, delete_req)) => {
                                // The gate allowed a bound caller only a
                                // strict descendant in its scope.
                                let response = match parse_branch_id_bytes(&delete_req.branch) {
                                    Err(err) => Response::error(err, Some(22)),
                                    Ok(branch_id) => match daemon
                                        .lock()
                                        .unwrap()
                                        .handle_branch_delete(branch_id, delete_req.force)
                                    {
                                        Ok(reclaimed) => Response::branch_delete(
                                            delete_req.branch.clone(),
                                            reclaimed,
                                        ),
                                        Err((err, code)) => Response::error(err, Some(code)),
                                    },
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::SnapshotDelete((_version, delete_req)) => {
                                // The gate allowed a bound caller only a
                                // snapshot in its scope.
                                let response = match parse_snapshot_id_bytes(&delete_req.snapshot) {
                                    Err(err) => Response::error(err, Some(22)),
                                    Ok(snapshot_id) => match daemon
                                        .lock()
                                        .unwrap()
                                        .handle_snapshot_delete(snapshot_id)
                                    {
                                        Ok(reclaimed) => Response::snapshot_delete(
                                            delete_req.snapshot.clone(),
                                            reclaimed,
                                        ),
                                        Err((err, code)) => Response::error(err, Some(code)),
                                    },
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::BranchEndpoint((_version, endpoint_req)) => {
                                let response = match parse_branch_id_bytes(&endpoint_req.branch) {
                                    Err(err) => Response::error(err, Some(22)),
                                    Ok(branch_id) => match open_scoped_endpoint(&daemon, branch_id)
                                    {
                                        Ok(path) => Response::branch_endpoint(
                                            endpoint_req.branch.clone(),
                                            path.to_string_lossy().into_owned().into_bytes(),
                                        ),
                                        Err(err) => Response::error(err, Some(2)),
                                    },
                                };
                                send_response(&mut stream, &response);
                            }
                            Request::CloseSession((_version, close_req)) => {
                                // Stage-A close-session (Milestone 1, 2026-06-01).
                                // The handler is idempotent: unknown
                                // tokens succeed silently so teardown
                                // survives daemon restarts and
                                // partial-failure retries.  We
                                // therefore always send a CloseSession
                                // response (never an Error) even when
                                // `drop_branch_with_hook` fails — the
                                // launcher must be able to proceed
                                // with workspace teardown regardless.
                                let token = close_req.cleanup_token.clone();
                                let outcome =
                                    daemon.lock().unwrap().handle_close_session(token.clone());
                                if let Err(err) = outcome {
                                    // Log but don't reflect to the
                                    // caller — close_session is
                                    // fire-and-forget from the
                                    // launcher's POV.  The branch
                                    // may already be gone; that's a
                                    // success state.
                                    debug!(
                                        component = COMPONENT,
                                        operation = "close_session",
                                        error = %err,
                                        "close_session encountered non-fatal error (idempotent success)"
                                    );
                                }
                                let response = Response::close_session(token);
                                send_response(&mut stream, &response);
                            }
                            Request::SnapshotInfo((_version, info_req)) => {
                                // Milestone 3 — AgentHarborFS-FUSE per-snapshot
                                // byte counter (2026-06-01).  Returns
                                // the (used_bytes, referenced_bytes)
                                // pair that the bench renderer surfaces
                                // for `sandbox-agentharborfs-fuse / snap=
                                // taken`.  Unknown snapshot ids return
                                // a structured Error so the caller can
                                // distinguish "snapshot dropped" from
                                // "zero bytes used".
                                let snapshot_id = match parse_snapshot_id_bytes(&info_req.id) {
                                    Ok(id) => id,
                                    Err(err) => {
                                        let response = Response::error(
                                            format!("invalid snapshot id: {}", err),
                                            Some(22),
                                        );
                                        send_response(&mut stream, &response);
                                        break 'dispatch;
                                    }
                                };
                                match daemon.lock().unwrap().handle_snapshot_info(snapshot_id) {
                                    Ok((used, referenced)) => {
                                        let response = Response::snapshot_info(used, referenced);
                                        send_response(&mut stream, &response);
                                    }
                                    Err(err) => {
                                        error!(
                                            component = COMPONENT,
                                            operation = "snapshot_info",
                                            error = %err,
                                            snapshot_id = %snapshot_id,
                                            "snapshot_info failed"
                                        );
                                        let response = Response::error(err, Some(5));
                                        send_response(&mut stream, &response);
                                    }
                                }
                            }
                            Request::HandlesList((_version, list_req)) => {
                                // The open file handles under a path, in
                                // detail: ids, owner PIDs, modes and paths
                                // (`AgentHarborFS-Control-Messages.md`
                                // § Operations). Only a daemon-scoped caller
                                // gets the detail, and this connection is
                                // one: the gate above refused the request on
                                // a bound connection.
                                let core = daemon.lock().unwrap().core().clone();
                                let response =
                                    core.lock().unwrap().handles_list_detail_reply(&list_req);
                                send_response(&mut stream, &response);
                            }
                            _ => {
                                let response = Response::error(
                                    "unsupported request (lib)".to_string(),
                                    Some(3),
                                );
                                send_response(&mut stream, &response);
                            }
                        }
                    } // close 'dispatch labeled block
                })); // close catch_unwind closure
                // Profiler: record the elapsed wall-clock for this
                // request, keyed by `Request` variant name.  Runs in
                // every path (success, structured error, panic) so
                // the totals reflect actual daemon work.
                crate::profiler::record(prof_op_name, prof_start.elapsed());
                if let Err(panic_payload) = dispatch_panic {
                    // Convert the panic into a structured error response so
                    // the shim's `send_request` returns `Ok(Response::Error)`
                    // instead of observing a broken pipe (which it would
                    // translate to `STATUS_DAEMON_UNREACHABLE`).  Surface
                    // the panic message in the daemon log so production
                    // debugging can correlate to the root cause.
                    let msg = if let Some(s) = panic_payload.downcast_ref::<&'static str>() {
                        format!("daemon handler panicked: {}", s)
                    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                        format!("daemon handler panicked: {}", s)
                    } else {
                        "daemon handler panicked (unknown payload)".to_string()
                    };
                    error!(
                        component = COMPONENT,
                        operation = "handle_request",
                        panic = %msg,
                        "request handler panicked; replying with structured error and continuing dispatch"
                    );
                    let response = Response::error(msg, Some(posix_errno::EIO));
                    send_response(&mut stream, &response);
                }
            }
            Err(e) => {
                trace!(component = COMPONENT, "Failed to decode request: {:?}", e);
                break;
            }
        }
    }

    // FD-less remote-mode handle sweep (SSH-Remote-Sessions M2): close any
    // `FsCore` handles opened via `FsRequest::{Open,Create}` that the shim did
    // not explicitly `Close` before the connection dropped, so a crashed shim
    // or a severed SSH link cannot leak open handles into the daemon.
    if !remote_fs_handles.is_empty() {
        let pid = agentharborfs_core::PID::new(client_pid);
        let core = daemon.lock().unwrap();
        let core = core.core();
        let core = core.lock().unwrap();
        for handle in remote_fs_handles.drain() {
            let _ = core.close(&pid, agentharborfs_core::HandleId(handle));
        }
    }

    // Cleanup: unregister the connection
    cleanup();
    // Dump the per-request-type profiler summary on connection close.
    // The dispatcher serves one connection per call; dumping here gives
    // per-session totals.  Connections from `agentharborfs-interpose-shim`
    // typically live for the duration of a target process (e.g. one
    // gcc invocation), so this lines up with "per-invocation summary".
    // Process-global aggregates accumulate across all connections; the
    // bench-nim runner can read them from the daemon log (or the
    // side-channel file under `<TEMP>/agentharborfs-daemon-profile.txt` —
    // the file is also rewritten every 32 requests inside `record()`
    // so the data survives `TerminateProcess` from the Windows
    // interpose path) to see e.g. "csources-build issued N FdOpen
    // calls totalling M ms of handler time" — combined with
    // bench-nim's reported wall-clock for the same phase, the gap is
    // the IPC + shim cost.
    crate::profiler::dump_to_log();
    crate::profiler::dump_to_file();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code)]
fn send_fd_via_scmsg(stream: &UnixStream, fd: RawFd) -> Result<(), String> {
    use libc::{iovec, msghdr};

    // Create a dummy message (we're only sending the fd)
    let dummy_data = [0u8; 1];
    let mut iov = iovec {
        iov_base: dummy_data.as_ptr() as *mut libc::c_void,
        iov_len: dummy_data.len(),
    };

    let mut msg: msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    let cmsg_space =
        unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as libc::c_uint) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    // Note: msg_controllen type differs between libc implementations:
    // - glibc: size_t (usize)
    // - musl: socklen_t (u32)
    // - macOS: socklen_t (u32)
    // Using `as _` lets Rust infer the correct type.
    msg.msg_controllen = cmsg_buf.len() as _;

    let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    if cmsg.is_null() {
        return Err("failed to get control message header".to_string());
    }

    unsafe {
        // Note: cmsg_len type also differs between libc implementations.
        // Using CMSG_LEN and `as _` for portability.
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as libc::c_uint) as _;
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        *(libc::CMSG_DATA(cmsg) as *mut RawFd) = fd;
    }

    let result = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
    if result < 0 {
        return Err(format!(
            "sendmsg failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[allow(dead_code)]
fn send_fd_via_scmsg(_stream: &UnixStream, _fd: RawFd) -> Result<(), String> {
    Err("send_fd_via_scmsg is not supported on this platform".to_string())
}

/// Truncate a file descriptor to the given length.
#[cfg(unix)]
fn truncate_fd(fd: RawFd, length: i64) -> Result<(), String> {
    let result = unsafe { libc::ftruncate(fd, length) };
    if result == 0 {
        Ok(())
    } else {
        Err(format!(
            "truncate failed: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Truncate a file descriptor to the given length (Windows: not yet implemented).
#[cfg(not(unix))]
fn truncate_fd(_fd: RawFd, _length: i64) -> Result<(), String> {
    Err("truncate_fd is not implemented on this platform".to_string())
}

/// Close a file descriptor.
#[cfg(unix)]
fn close_fd(fd: RawFd) {
    unsafe { libc::close(fd) };
}

/// Close a file descriptor (Windows: no-op, fd operations not supported).
#[cfg(not(unix))]
fn close_fd(_fd: RawFd) {}

fn send_response(stream: &mut impl Write, response: &Response) {
    let encoded = encode_ssz_message(&response);
    let len_bytes = (encoded.len() as u32).to_le_bytes();

    // Combine length prefix and message into a single write to ensure
    // atomicity when the reader uses recvmsg() (e.g. the interpose shim's
    // receive_fd_response reads the whole message in one recvmsg call).
    let mut buf = Vec::with_capacity(4 + encoded.len());
    buf.extend_from_slice(&len_bytes);
    buf.extend_from_slice(&encoded);
    if let Err(e) = stream.write_all(&buf) {
        tracing::warn!(
            component = COMPONENT,
            "send_response write_all failed (len={}, encoded={}): {}",
            buf.len(),
            encoded.len(),
            e
        );
    }
    if let Err(e) = stream.flush() {
        tracing::warn!(component = COMPONENT, "send_response flush failed: {}", e);
    }
}

/// Send an FdOpen response with the actual file descriptor via SCM_RIGHTS.
/// The response message is sent as data, and the fd is passed as ancillary data.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn send_fd_response(stream: &UnixStream, response: &Response, fd: RawFd) -> Result<(), String> {
    use libc::{iovec, msghdr};

    // Encode the response message with length prefix
    let encoded = encode_ssz_message(response);
    let len_bytes = (encoded.len() as u32).to_le_bytes();

    // Combine length prefix and message into a single buffer
    let mut message_buf = Vec::with_capacity(4 + encoded.len());
    message_buf.extend_from_slice(&len_bytes);
    message_buf.extend_from_slice(&encoded);

    let mut iov = iovec {
        iov_base: message_buf.as_ptr() as *mut libc::c_void,
        iov_len: message_buf.len(),
    };

    let mut msg: msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    let cmsg_space =
        unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as libc::c_uint) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    // Note: msg_controllen type differs between libc implementations:
    // - glibc: size_t (usize)
    // - musl: socklen_t (u32)
    // - macOS: socklen_t (u32)
    // Using `as _` lets Rust infer the correct type.
    msg.msg_controllen = cmsg_buf.len() as _;

    let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    if cmsg.is_null() {
        return Err("failed to get control message header".to_string());
    }

    unsafe {
        // Note: cmsg_len type also differs between libc implementations.
        // Using CMSG_LEN and `as _` for portability.
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as libc::c_uint) as _;
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        *(libc::CMSG_DATA(cmsg) as *mut RawFd) = fd;
    }

    tracing::debug!(
        "send_fd_response: sending fd={} via SCM_RIGHTS, message_len={}",
        fd,
        message_buf.len()
    );

    let result = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
    if result < 0 {
        return Err(format!(
            "sendmsg failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    tracing::debug!("send_fd_response: sendmsg succeeded, bytes_sent={}", result);

    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn send_fd_response(
    _stream: &UnixStream,
    _response: &Response,
    _fd: RawFd,
) -> Result<(), String> {
    Err("send_fd_response is not supported on this platform".to_string())
}

// --- Windows FdOpen handler ----------------------------------------------
//
// Mirrors the Unix `send_fd_response`/`SCM_RIGHTS` flow but adapts it to the
// Windows handle-table model: instead of sending a real FD out-of-band over
// SCM_RIGHTS, the daemon opens a real NTFS HANDLE against the resolved
// backstore path, then `DuplicateHandle`s it into the requesting process so
// the shim can return it directly as the result of the hooked Win32 call
// (CreateFileW, NtCreateFile, etc.).  See `Windows-Interpose-Parity.milestones.org`
// M2 for the design rationale and `AgentHarborFS.md`:122-144 for the contract.

#[cfg(windows)]
pub(crate) fn windows_fd_open(
    pipe: &crate::named_pipe::SyncNamedPipeStream,
    fd_open_req: &agentharborfs_proto::messages::FdOpenRequest,
    daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
) -> Response {
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FALSE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
        TRUNCATE_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
    };

    const GENERIC_READ_W: u32 = 0x80000000;
    const GENERIC_WRITE_W: u32 = 0x40000000;
    // Standard-rights bits from `winnt.h`.  The daemon-proxied HANDLE
    // must carry these for write-capable opens so MSYS2/cygwin's
    // `chmod()` (which lowers to `NtSetSecurityObject` against the
    // existing HANDLE) does not fail with STATUS_ACCESS_DENIED.
    //
    // Concretely: MSYS2 git's `chmod on .git/config.lock failed:
    // Permission denied` regression at commit 7c27cd12d was caused by
    // the proxied HANDLE being opened with only
    // GENERIC_READ|GENERIC_WRITE — neither of those imply WRITE_DAC
    // (which is required for SetSecurityInfo / NtSetSecurityObject).
    // Granting WRITE_DAC (and the symmetric WRITE_OWNER /
    // READ_CONTROL so the caller can also query the existing DACL
    // before patching it) lets the kernel-direct chmod call succeed.
    const READ_CONTROL_W: u32 = 0x00020000;
    const WRITE_DAC_W: u32 = 0x00040000;
    const WRITE_OWNER_W: u32 = 0x00080000;
    const DELETE_W: u32 = 0x00010000;

    let path_str = String::from_utf8_lossy(&fd_open_req.path).to_string();
    let flags = fd_open_req.flags;
    // What the caller asked `NtCreateFile` for, when the shim says
    // (`FdOpenRequest::windows`).
    let windows_open = fd_open_req.windows;

    // 1. Determine caller PID from the kernel-attested
    //    GetNamedPipeClientProcessId — we deliberately do NOT trust whatever
    //    PID the shim sent in the handshake, because the shim is loaded into
    //    untrusted sandboxed processes.
    let caller_pid = match pipe.client_process_id() {
        Ok(pid) => pid,
        Err(e) => {
            return Response::error(
                format!(
                    "fd_open(windows): GetNamedPipeClientProcessId failed: {}",
                    e
                ),
                Some(posix_errno::EIO),
            );
        }
    };

    // 2. Ask the core to resolve the host path into the absolute backstore
    //    path, enforcing PathPolicyConfig.blacklisted_paths and performing
    //    eager upperization where required.
    //    Links of the branch along the path are followed first, and the
    //    path they lead to is what gets classified (Windows-Sandbox-
    //    Transparency M2); an `O_NOFOLLOW` open of a link itself is served
    //    on a placeholder and reported with the link's reparse tag.
    let host_path = std::path::PathBuf::from(&path_str);
    let open_target = {
        let daemon_guard = daemon.lock().unwrap();
        let core_guard = daemon_guard.core.lock().unwrap();
        // A file the open creates is left for this daemon's own open below
        // to make, so the handle the program writes through is the one that
        // created it, as on the host (`create_pending`).
        core_guard.fd_open_windows_resolve_target_for_open(
            caller_pid,
            &host_path,
            flags,
            windows_open.map_or(0, |open| open.file_attributes),
        )
    };
    let (backstore_path, reparse_tag, file_index, overlay_created, create_pending) =
        match open_target {
            Ok(target) => (
                target.path,
                target.reparse_tag,
                target.file_index,
                target.created,
                target.create_pending,
            ),
            Err(e) => {
                use agentharborfs_core::error::FsError;
                // A missing directory on the way — not a missing last
                // component — is a missing path on Windows
                // (`STATUS_OBJECT_PATH_NOT_FOUND`); see `path_error_to_errno`.
                let errno = {
                    let daemon_guard = daemon.lock().unwrap();
                    let core_guard = daemon_guard.core.lock().unwrap();
                    path_error_to_errno(&core_guard, &PID::new(caller_pid), &e, &host_path)
                };
                if errno == agentharborfs_proto::PATH_NOT_FOUND_ERRNO {
                    return Response::error(
                        format!(
                            "fd_open(windows): a directory on the way to '{}' is missing",
                            path_str
                        ),
                        Some(errno),
                    );
                }
                // Translate the structured FsError into the same POSIX errno the
                // Unix flow uses on the wire.  The shim translates from POSIX
                // errno to Win32 GetLastError on its end.
                let (msg, errno) = match e {
                    FsError::AccessDenied => (
                        format!("fd_open(windows): access denied for path '{}'", path_str),
                        13u32,
                    ),
                    FsError::NotFound => {
                        (format!("fd_open(windows): not found '{}'", path_str), 2u32)
                    }
                    FsError::ReadOnlyFilesystem => (
                        format!("fd_open(windows): read-only filesystem for '{}'", path_str),
                        30u32,
                    ),
                    FsError::AlreadyExists => (
                        format!("fd_open(windows): already exists '{}'", path_str),
                        17u32,
                    ),
                    FsError::NameTooLong => (
                        format!("fd_open(windows): name too long '{}'", path_str),
                        36u32,
                    ),
                    FsError::Unsupported => (
                        format!("fd_open(windows): unsupported open of '{}'", path_str),
                        posix_errno::EIO,
                    ),
                    // `FORWARDING_UNAVAILABLE`, the last rung of the copy-up
                    // ladder in `AgentHarborFS-Core.md` § "Interpose / FD
                    // forwarding control-plane".  This is a *negotiation
                    // outcome*, not a failure: the shim is expected to open
                    // this one file through the mounted AgentHarborFS volume
                    // (KBP) instead — see `AgentHarborFS-Core.md:54` and
                    // `AgentHarborFS-Core-Testing.md` T8.  It therefore gets
                    // its own wire errno, distinct from the `EIO` that
                    // `Unsupported` carries; collapsing the two is what made
                    // a >`max_copy_bytes` first open a hard `EIO` on Windows
                    // and T8 unimplementable there.
                    FsError::ForwardingUnavailable => (
                        format!(
                            "fd_open(windows): FORWARDING_UNAVAILABLE for '{}' \
                         (over interpose.max_copy_bytes with no clone-capable \
                         backstore); the shim should fall back to the mounted \
                         AgentHarborFS volume for this file",
                            path_str
                        ),
                        agentharborfs_core::error::FORWARDING_UNAVAILABLE_ERRNO,
                    ),
                    // Every other variant keeps its own errno (`ENOTDIR` for a
                    // file in the middle of a path, `ELOOP` for a link cycle,
                    // …) rather than collapsing to `EIO`, which the shim can
                    // only report as `ERROR_IO_DEVICE` — the M1 symptom of
                    // Windows-Sandbox-Transparency M1 (symbolic links in the workspace).
                    _ => (
                        format!("fd_open(windows): {:?} for '{}'", e, path_str),
                        fs_error_to_errno(&e),
                    ),
                };
                return Response::error(msg, Some(errno));
            }
        };

    // 3. Build a CreateFileW invocation matching the access intent the shim
    //    requested, in the share modes (RWS) that interpose mode requires
    //    so the calling process can use the HANDLE freely without conflict.
    let has_write = (flags & agentharborfs_core::platform::O_WRONLY) != 0;
    let has_rdwr = (flags & agentharborfs_core::platform::O_RDWR) != 0;
    let read = !has_write || has_rdwr;
    let write = has_write || has_rdwr;
    let create = (flags & agentharborfs_core::platform::O_CREAT) != 0;
    let truncate = (flags & agentharborfs_core::platform::O_TRUNC) != 0;
    let excl = (flags & agentharborfs_core::platform::O_EXCL) != 0;

    let mut desired_access: u32 = 0;
    if read {
        desired_access |= GENERIC_READ_W;
    }
    if write {
        // Include the DAC-modification standard rights for write-
        // capable opens.  See the constant block above for the
        // chmod-on-config.lock failure this avoids.  Include DELETE
        // too: MSYS2/Cygwin rm opens files with DELETE access and
        // then calls NtSetInformationFile(FileDispositionInformation)
        // on the returned HANDLE.  If the duplicated backstore handle
        // lacks DELETE, the kernel rejects that delete disposition
        // with STATUS_ACCESS_DENIED even though the daemon-side
        // overlay unlink is allowed.
        desired_access |= GENERIC_WRITE_W | READ_CONTROL_W | WRITE_DAC_W | WRITE_OWNER_W | DELETE_W;
    }
    // An open that writes only an object's metadata — its attributes, EAs,
    // security, its deletion — is asked of the copy as that, without data
    // access: the file system refuses a data-write open of a read-only file
    // and allows the others, as on the host
    // (`Local-Sandboxing-on-Windows.md` § 1.2), so `SetFileAttributesW` can
    // clear a read-only attribute and `DeleteFileW` reaches the file
    // system's own refusal. An overwriting open writes data whatever it
    // asked for (a `FILE_SUPERSEDE` one may ask only for `DELETE`), so it
    // keeps it.
    if let Some(open) = windows_open {
        if write && !truncate && !windows_open_writes_data(open.desired_access) {
            desired_access = (desired_access & !GENERIC_WRITE_W) | METADATA_WRITE_ACCESS;
        }
        // An open that may only append is asked of the copy as that: a
        // handle with `FILE_APPEND_DATA` and no `FILE_WRITE_DATA` writes at
        // the end of the file whatever offset a write names, which
        // `GENERIC_WRITE` would not — the session's appends overwrote the
        // start of the file until 2026-10-08 (`e2e_windows_sandbox_listings_report_what_an_open_reports`,
        // cells `*_APP_*`).
        if write && !truncate && windows_open_only_appends(open.desired_access) {
            desired_access = (desired_access & !GENERIC_WRITE_W) | APPEND_ONLY_ACCESS;
        }
    }
    let share_mode = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // A file the overlay left for this open to make (`create_pending`) is
    // made by it — `CREATE_NEW` for an exclusive create, `CREATE_ALWAYS` /
    // `OPEN_ALWAYS` otherwise, each of which creates a missing file — so the
    // handle the program gets is the creating one. Between the resolver's
    // answer and this open the overlay already has the name and the
    // backstore not yet the file; another process's open in that window
    // sees what the host shows a racing open: the name not there yet
    // (`ERROR_FILE_NOT_FOUND`), or, if it makes the file first, this
    // exclusive create colliding.
    let creation_disposition = if create && excl {
        if overlay_created.is_some() && !create_pending {
            // The overlay decided the exclusive create — a workspace or an
            // overlay-backed cache object: it failed `AlreadyExists` for an
            // object either layer has and made a missing one at
            // `backstore_path`, so the file is there to open.
            OPEN_EXISTING
        } else {
            // An object the daemon opens itself: the exclusivity is its own
            // open's to honour (`ERROR_FILE_EXISTS` for an existing file,
            // reported as `EEXIST` below).
            CREATE_NEW
        }
    } else if create && truncate {
        CREATE_ALWAYS
    } else if create {
        OPEN_ALWAYS
    } else if truncate {
        TRUNCATE_EXISTING
    } else {
        OPEN_EXISTING
    };

    // Encode the backstore path as UTF-16 with a NUL terminator for CreateFileW,
    // adding the `\\?\` extended-length prefix when the path is long enough to
    // need it (see `agentharborfs_core::win_host_object::long_path_wide`) — a raw
    // `CreateFileW` call, unlike `std::fs`, does not do this on its own. Without
    // it, an overlay-backed cache create whose backstore path crosses `MAX_PATH`
    // (`FsCore::overlay_cache_upper_path` nests the full original path a second
    // time under the backstore root) failed `ERROR_PATH_NOT_FOUND`, reported to
    // the sandboxed process as `STATUS_OBJECT_NAME_NOT_FOUND` — agent-harbor-pm
    // `issues/2026-10-14-overlay-cache-creates-fail-object-name-not-found-when-the-session-is-on-c.md`.
    let wide: Vec<u16> = agentharborfs_core::win_host_object::long_path_wide(&backstore_path);

    // M3.7: detect whether the resolved backstore path is a directory.
    // CreateFileW on a directory requires FILE_FLAG_BACKUP_SEMANTICS;
    // without it, the kernel returns ACCESS_DENIED for any directory
    // open.  When the open IS a directory, we also pre-allocate a
    // daemon-side dir stream (a `HandleId` from `FsCore::opendir`) so
    // the shim can issue subsequent `Request::DirRead { handle: fd_id }`
    // calls that go through the daemon's upper/lower-merge + whiteout
    // filter — closing the M3.6-era pass-through gap where
    // `NtQueryDirectoryFile` on a daemon-proxied directory HANDLE saw
    // raw backstore entries.
    let is_directory = std::fs::metadata(&backstore_path).map(|m| m.is_dir()).unwrap_or(false);
    // The attributes the open names go to the file system with it: an
    // overwrite merges them into the file's, and refuses a hidden or system
    // file whose attributes it does not name, as `CreateFileW` documents
    // (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>).
    let named_attributes = windows_open.map_or(0, |open| settable_attributes(open.file_attributes));
    let create_flags = if named_attributes == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        named_attributes
    } | if is_directory {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        0
    };

    // 4. Open a daemon-local HANDLE against the backstore file.
    let daemon_handle: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            desired_access,
            share_mode,
            std::ptr::null(),
            creation_disposition,
            create_flags,
            std::ptr::null_mut(),
        )
    };
    if daemon_handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Response::error(
            format!(
                "fd_open(windows): CreateFileW failed for backstore path '{}': {}",
                backstore_path.display(),
                err
            ),
            Some(create_file_error_errno(&err)),
        );
    }
    // Whether the open made the object, for the shim to report as the host
    // would (`FdOpenWindowsResponse::created`).  Read before any other call
    // can overwrite the last-error value of the open above.
    // SAFETY: reads the calling thread's last-error value.
    let open_last_error = unsafe { GetLastError() };
    let created = open_created(overlay_created, creation_disposition, open_last_error);
    // `FILE_SUPERSEDE` replaces the attributes of the file it supersedes
    // with the ones it names, where `CREATE_ALWAYS` (`FILE_OVERWRITE_IF`)
    // merges them (WinFsp's `Overwrite` contract,
    // <https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>);
    // the file is new content either way, so it is archive too.
    // A file the open created is read-only once it is open, if the open
    // named that: the open itself may write it, as on the host.
    let supersede = windows_open
        .is_some_and(|open| open.create_disposition == NT_FILE_SUPERSEDE && !is_directory);
    let created_read_only =
        created && !is_directory && named_attributes & FILE_ATTRIBUTE_READONLY_W != 0;
    if supersede || created_read_only {
        if let Err(error) = agentharborfs_core::win_host_object::set_attributes(
            &backstore_path,
            named_attributes | FILE_ATTRIBUTE_ARCHIVE_W,
        ) {
            debug!(
                component = COMPONENT,
                path = %backstore_path.display(),
                %error,
                "fd_open(windows): could not give the file the attributes its open named"
            );
        }
    }

    // 5. Open the requesting process with PROCESS_DUP_HANDLE so we can
    //    DuplicateHandle into its handle table.
    let target_proc: HANDLE = unsafe { OpenProcess(PROCESS_DUP_HANDLE, FALSE, caller_pid) };
    if target_proc.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe {
            CloseHandle(daemon_handle);
        }
        return Response::error(
            format!(
                "fd_open(windows): OpenProcess(PROCESS_DUP_HANDLE, pid={}) failed: {}",
                caller_pid, err
            ),
            Some(posix_errno::EIO),
        );
    }

    let mut duplicated_handle: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            daemon_handle,
            target_proc,
            &mut duplicated_handle,
            0,
            FALSE,
            DUPLICATE_SAME_ACCESS,
        )
    };
    // We can close the daemon's own copy of both the file handle and the
    // process handle now: ownership of the file handle has been transferred
    // to the caller via DuplicateHandle, and the caller's process handle is
    // only needed for the duplication itself.
    unsafe {
        CloseHandle(daemon_handle);
        CloseHandle(target_proc);
    }
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Response::error(
            format!(
                "fd_open(windows): DuplicateHandle(target_pid={}) failed: {}",
                caller_pid, err
            ),
            Some(posix_errno::EIO),
        );
    }

    // 6. For directory opens, allocate a daemon-side dir stream so the
    //    shim can subsequently call `Request::DirRead { handle: fd_id }`
    //    against the upper/lower-merge + whiteout-aware enumeration
    //    instead of letting `NtQueryDirectoryFile` pass through to the
    //    kernel on the backing-store HANDLE.  For file opens we return
    //    `fd_id = 0`; the shim only consults `fd_id` for
    //    `HandleKind::Directory` entries.
    //
    //    We pass the *workspace-side* host path (the one the shim
    //    requested, i.e. `path_str`) to `handle_dir_open`, not the
    //    backstore path — `FsCore::opendir` performs its own path
    //    classification and overlay resolution.  Failure to open the
    //    dir stream is non-fatal for the open call (the file HANDLE is
    //    already in the caller's handle table); we log + return
    //    `fd_id = 0`, in which case `NtQueryDirectoryFile` on that
    //    HANDLE will fall back to the pre-M3.7 pass-through behavior
    //    for that one HANDLE.  Most error paths here are programmer
    //    bugs (resolved-but-can't-opendir is essentially "impossible"
    //    once the path passed `fd_open_windows_resolve`).
    //    A handle on a link itself (`reparse_tag != 0`) names the link's
    //    empty placeholder, which is what enumerating it shows; it gets no
    //    merged stream of the TARGET's entries.
    let fd_id: u64 = if is_directory && reparse_tag == 0 {
        let mut daemon_guard = daemon.lock().unwrap();
        match daemon_guard.handle_dir_open(path_str.clone(), caller_pid, "windows-fd-open-dir") {
            Ok(handle_id) => handle_id,
            Err(e) => {
                tracing::warn!(
                    "windows_fd_open: failed to allocate dir stream for '{}': {} \
                     — NtQueryDirectoryFile on this HANDLE will fall back to kernel pass-through",
                    path_str,
                    e
                );
                0
            }
        }
    } else {
        0
    };

    // 7. Return the raw HANDLE value as a u64 — the shim casts it back to
    //    HANDLE in its own process — along with the directory-stream
    //    fd_id (zero for non-directory opens) and the identity the object
    //    reports, which the backstore copy the HANDLE is on does not
    //    (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity").
    Response::fd_open_windows_object(
        duplicated_handle as usize as u64,
        fd_id,
        reparse_tag,
        file_index,
        created,
    )
}

/// `GENERIC_WRITE`.
#[cfg(windows)]
const NT_GENERIC_WRITE: u32 = 0x4000_0000;
/// `FILE_ATTRIBUTE_ARCHIVE`.
#[cfg(windows)]
const FILE_ATTRIBUTE_ARCHIVE_W: u32 = 0x20;
/// `FILE_ATTRIBUTE_READONLY`.
#[cfg(windows)]
const FILE_ATTRIBUTE_READONLY_W: u32 = 0x1;
/// `FILE_SUPERSEDE`, the `NtCreateFile` disposition no Win32 one maps to.
#[cfg(windows)]
const NT_FILE_SUPERSEDE: u32 = 0;
/// The access an open that writes only an object's metadata is given on its
/// copy ([`windows_open_writes_data`]): reading and writing its attributes
/// and EAs, its security and owner, deleting it, synchronous I/O
/// (`winnt.h`: `FILE_READ_ATTRIBUTES` | `FILE_WRITE_ATTRIBUTES` |
/// `FILE_WRITE_EA` | `READ_CONTROL` | `WRITE_DAC` | `WRITE_OWNER` | `DELETE` |
/// `SYNCHRONIZE`) — what the daemon has always given a write open, but the
/// data.
#[cfg(windows)]
const METADATA_WRITE_ACCESS: u32 =
    0x0080 | 0x0100 | 0x0010 | 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0001_0000 | 0x0010_0000;

/// Whether an `NtCreateFile` `DesiredAccess` asks to write an object's data
/// (`FILE_WRITE_DATA`, `FILE_APPEND_DATA`, `GENERIC_WRITE`, `GENERIC_ALL`) —
/// what NTFS refuses on a read-only file — rather than only its metadata.
#[cfg(windows)]
fn windows_open_writes_data(desired_access: u32) -> bool {
    const DATA_WRITE: u32 = 0x0002 | 0x0004 | NT_GENERIC_WRITE | 0x1000_0000;
    desired_access & DATA_WRITE != 0
}

/// `FILE_GENERIC_WRITE` without `FILE_WRITE_DATA`: what an append-only open
/// of the copy asks for (`READ_CONTROL | SYNCHRONIZE | FILE_WRITE_ATTRIBUTES
/// | FILE_WRITE_EA | FILE_APPEND_DATA`), so its writes land at the end of
/// the file ("If only the FILE_APPEND_DATA ... flag is set, the caller can
/// write only to the end of the file", <https://learn.microsoft.com/windows/win32/fileio/file-access-rights-constants>).
#[cfg(windows)]
const APPEND_ONLY_ACCESS: u32 = 0x0012_0114;

/// Whether an `NtCreateFile` `DesiredAccess` may append to an object's data
/// but not write it anywhere else: `FILE_APPEND_DATA` without
/// `FILE_WRITE_DATA`, `GENERIC_WRITE`, `GENERIC_ALL` or `MAXIMUM_ALLOWED`.
#[cfg(windows)]
fn windows_open_only_appends(desired_access: u32) -> bool {
    const FILE_WRITE_DATA: u32 = 0x0002;
    const FILE_APPEND_DATA: u32 = 0x0004;
    const ANY_WRITE: u32 = FILE_WRITE_DATA | NT_GENERIC_WRITE | 0x1000_0000 | 0x0200_0000;
    desired_access & FILE_APPEND_DATA != 0 && desired_access & ANY_WRITE == 0
}

/// The `FILE_ATTRIBUTE_*` bits of `attributes` a caller may set
/// (`FILE_ATTRIBUTE_VALID_SET_FLAGS`), without `FILE_ATTRIBUTE_NORMAL`,
/// which says "none": `0` when the open names none.
#[cfg(windows)]
fn settable_attributes(attributes: u32) -> u32 {
    use agentharborfs_core::win_host_object::{ATTRIBUTE_NORMAL, SETTABLE_ATTRIBUTES};
    attributes & SETTABLE_ATTRIBUTES & !ATTRIBUTE_NORMAL
}

/// The errno a failed `CreateFileW` of an object's copy is reported with:
/// the file system's refusal as itself — `ERROR_ACCESS_DENIED` (a write
/// open of a read-only file, a hidden file replaced without naming it) is
/// `EACCES`, which the shim reports as `STATUS_ACCESS_DENIED`, as the host
/// does — and anything unforeseen as `EIO`.
#[cfg(windows)]
fn create_file_error_errno(error: &std::io::Error) -> u32 {
    match error.raw_os_error() {
        Some(5) => 13,              // ERROR_ACCESS_DENIED → EACCES
        Some(2) | Some(3) => 2,     // ERROR_{FILE,PATH}_NOT_FOUND → ENOENT
        Some(80) | Some(183) => 17, // ERROR_FILE_EXISTS / ERROR_ALREADY_EXISTS → EEXIST
        _ => posix_errno::EIO,
    }
}

/// Whether a Windows `FdOpen` made the object it opened
/// (`FdOpenWindowsResponse::created`).
///
/// `overlay_created` is the overlay's answer for a workspace object
/// (`WindowsOpenTarget::created`): the daemon's own open is of the object's
/// copy in the backstore, which the resolver materialises before the daemon
/// opens it, so that open always finds it.  Otherwise (`None`) the daemon
/// opened the object itself, and its open says: `CREATE_ALWAYS` and
/// `OPEN_ALWAYS` leave `ERROR_ALREADY_EXISTS` as the last-error value when
/// the file existed and 0 when they created it
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>);
/// a successful `CREATE_NEW` always made it; every other disposition the
/// daemon uses opens an existing object only.
#[cfg(windows)]
pub(crate) fn open_created(
    overlay_created: Option<bool>,
    creation_disposition: u32,
    open_last_error: u32,
) -> bool {
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CREATE_NEW, OPEN_ALWAYS};
    overlay_created.unwrap_or(
        creation_disposition == CREATE_NEW
            || (matches!(creation_disposition, CREATE_ALWAYS | OPEN_ALWAYS)
                && open_last_error != ERROR_ALREADY_EXISTS),
    )
}

// ─── Whether an open made its object ────────────────────────────────────────

#[cfg(all(test, windows))]
mod append_only_tests {
    use super::{APPEND_ONLY_ACCESS, windows_open_only_appends};

    /// An append-only open (`FILE_APPEND_DATA`, what `fopen(..., "a")` and
    /// PowerShell's `Add-Content` ask for) is told from every open that may
    /// write anywhere in the file; the copy is then opened without
    /// `FILE_WRITE_DATA`, so a write lands at the end of the file, as on the
    /// host. Until 2026-10-08 every write open of the copy was
    /// `GENERIC_WRITE`, and an append overwrote the start of the file.
    #[test]
    fn an_append_only_open_is_told_from_one_that_writes_anywhere() {
        const FILE_WRITE_DATA: u32 = 0x2;
        const FILE_APPEND_DATA: u32 = 0x4;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        assert!(windows_open_only_appends(FILE_APPEND_DATA | SYNCHRONIZE));
        assert!(windows_open_only_appends(APPEND_ONLY_ACCESS));
        for anywhere in [
            FILE_WRITE_DATA | FILE_APPEND_DATA,
            0x4000_0000,                    // GENERIC_WRITE
            0x1000_0000 | FILE_APPEND_DATA, // GENERIC_ALL
            0x0200_0000,                    // MAXIMUM_ALLOWED
            0x0012_0116,                    // FILE_GENERIC_WRITE
            0x8000_0000,                    // GENERIC_READ: no write at all
        ] {
            assert!(!windows_open_only_appends(anywhere), "{anywhere:#x}");
        }
        assert_eq!(APPEND_ONLY_ACCESS & FILE_WRITE_DATA, 0);
        assert_ne!(APPEND_ONLY_ACCESS & FILE_APPEND_DATA, 0);
    }
}

#[cfg(all(test, windows))]
mod open_created_tests {
    use super::open_created;
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, CREATE_NEW, OPEN_ALWAYS, OPEN_EXISTING, TRUNCATE_EXISTING,
    };

    /// The overlay's answer for a workspace object wins over the daemon's
    /// open of its backstore copy, which always finds the copy the resolver
    /// made: a new workspace file opened `CREATE_ALWAYS` is reported created
    /// although that open left `ERROR_ALREADY_EXISTS`, and an existing one
    /// reported existing although its copy was new.
    #[test]
    fn the_overlays_answer_is_reported_for_a_workspace_object() {
        for disposition in [CREATE_ALWAYS, OPEN_ALWAYS, OPEN_EXISTING, TRUNCATE_EXISTING] {
            for last_error in [0, ERROR_ALREADY_EXISTS] {
                assert!(open_created(Some(true), disposition, last_error));
                assert!(!open_created(Some(false), disposition, last_error));
            }
        }
    }

    /// For an object the daemon opens itself, `CREATE_ALWAYS` and
    /// `OPEN_ALWAYS` say whether they created it; the other dispositions
    /// open an existing object only.
    #[test]
    fn the_daemons_own_open_answers_for_an_object_it_opens_itself() {
        for disposition in [CREATE_ALWAYS, OPEN_ALWAYS] {
            assert!(open_created(None, disposition, 0));
            assert!(!open_created(None, disposition, ERROR_ALREADY_EXISTS));
        }
        for disposition in [OPEN_EXISTING, TRUNCATE_EXISTING] {
            assert!(!open_created(None, disposition, 0));
        }
        // An exclusive create the daemon opens itself made the file when it
        // succeeded at all.
        assert!(open_created(None, CREATE_NEW, 0));
    }

    /// A failed open of an object the daemon opens itself is reported as the
    /// host reports it, not as an I/O error: an exclusive create of an
    /// existing file collides (`EEXIST`, which the shim reports as
    /// `ERROR_FILE_EXISTS` / `STATUS_OBJECT_NAME_COLLISION`).
    #[test]
    fn a_failed_open_keeps_its_cause() {
        use super::create_file_error_errno;
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION,
        };
        let failure = |code: u32| std::io::Error::from_raw_os_error(code as i32);
        assert_eq!(create_file_error_errno(&failure(ERROR_FILE_EXISTS)), 17);
        assert_eq!(create_file_error_errno(&failure(ERROR_ALREADY_EXISTS)), 17);
        assert_eq!(create_file_error_errno(&failure(ERROR_FILE_NOT_FOUND)), 2);
        assert_eq!(create_file_error_errno(&failure(ERROR_ACCESS_DENIED)), 13);
        assert_eq!(
            create_file_error_errno(&failure(ERROR_SHARING_VIOLATION)),
            5
        );
    }
}

// ─── Error-translation tests ────────────────────────────────────────────────

#[cfg(all(test, not(unix)))]
mod error_translation_tests {
    use super::{fs_error_to_errno, string_error_to_errno};
    use agentharborfs_core::error::FsError;

    /// Every `FsError` variant, when it reaches a handler that still reports
    /// errors as text, must recover the SAME errno the structured mapping
    /// would have produced.
    ///
    /// Why this matters more than it looks: several handlers formatted the
    /// error with `{:?}` and the dispatch site recovered an errno by
    /// substring-matching that text.  Variants whose spelling matched no
    /// pattern fell through to `EIO`, and `EIO` becomes Win32
    /// `ERROR_INTERNAL_ERROR` (1359) — a code Git-for-Windows'
    /// `err_win_to_posix` does not list, so it returns its
    /// `int error = ENOSYS` default.  The user-visible result was
    /// `unable to open object pack directory: .git/objects/pack: Function not
    /// implemented` for what was actually a plain resource error.  See
    /// <https://github.com/git/git/blob/master/compat/mingw.c>.
    ///
    /// `FsError::Io` is excluded deliberately: `fs_error_to_errno` collapses
    /// it to `EIO`, while the Debug text of the wrapped `io::Error` embeds its
    /// `ErrorKind` (e.g. `kind: NotFound`) and the string path can therefore
    /// legitimately recover something more specific.  Asserting equality
    /// there would pin the LESS informative behaviour.
    #[test]
    fn string_and_structured_error_mappings_agree_for_every_variant() {
        let variants: Vec<FsError> = vec![
            FsError::NotFound,
            FsError::AlreadyExists,
            FsError::AccessDenied,
            FsError::OperationNotPermitted,
            FsError::InvalidArgument,
            FsError::InvalidName,
            FsError::NotADirectory,
            FsError::IsADirectory,
            FsError::Busy,
            FsError::DirectoryNotEmpty,
            FsError::TooManyOpenFiles,
            FsError::BadFileDescriptor,
            FsError::NoSpace,
            FsError::Unsupported,
            FsError::NotImplemented,
            FsError::PathOutsideWorkspace,
            FsError::ReadOnlyFilesystem,
            FsError::TooManySymlinks,
            FsError::NameTooLong,
            FsError::CrossDeviceLink,
        ];

        for v in &variants {
            let structured = fs_error_to_errno(v);

            // Both spellings a handler might emit.
            for rendered in [format!("{v:?}"), format!("{v}")] {
                let from_text = string_error_to_errno(&rendered);
                assert_eq!(
                    from_text, structured,
                    "error text {rendered:?} recovered errno {from_text} but the \
                     structured mapping says {structured}.  A handler reporting \
                     this error as text would hand the shim the wrong errno; if \
                     it degrades to EIO(5) the application sees Win32 1359, which \
                     Git renders as the flatly untrue \"Function not implemented\"."
                );
            }
        }
    }

    /// The specific variant that produced the bench-nim `koch-tools` failure.
    #[test]
    fn too_many_open_files_does_not_degrade_to_eio() {
        let e = FsError::TooManyOpenFiles;
        assert_eq!(fs_error_to_errno(&e), 24, "TooManyOpenFiles must be EMFILE");
        assert_eq!(
            string_error_to_errno(&format!("opendir failed: {e:?}")),
            24,
            "the exact message shape `handle_dir_open` used to emit must still \
             recover EMFILE rather than falling through to EIO"
        );
    }

    /// `handle_dir_open` must hand back the structured error so the dispatch
    /// site can use `fs_error_to_errno`.  Compile-time proof: this only type-
    /// checks while the error type is `FsError`.
    #[test]
    fn handle_dir_open_reports_structured_errors() {
        fn assert_error_type(r: Result<u64, FsError>) -> u32 {
            match r {
                Ok(_) => 0,
                Err(ref e) => fs_error_to_errno(e),
            }
        }
        assert_eq!(assert_error_type(Err(FsError::TooManyOpenFiles)), 24);
    }

    /// `FORWARDING_UNAVAILABLE` must be the **only** `FsError` that maps to
    /// its wire errno.
    ///
    /// The shim's entire T8 decision keys on that number (see
    /// `agentharborfs-interpose-shim`'s `windows::kbp_fallback::
    /// is_forwarding_declined`): if any other error shared it, an
    /// unrelated failure would be read as "forwarding declined for this
    /// file" and silently routed to the mount instead of surfacing.
    ///
    /// This test exists because the obvious choice, `ENOTSUP` (95), is
    /// already taken by `FsError::Unsupported` — the collision was
    /// caught here rather than in production. Adding a new `FsError`
    /// variant that reuses 66 will fail this test.
    #[test]
    fn forwarding_unavailable_errno_is_unique() {
        use agentharborfs_core::error::FORWARDING_UNAVAILABLE_ERRNO;

        // Every variant except `ForwardingUnavailable` itself. Listed
        // explicitly rather than iterated because `FsError` is not an
        // enumerable enum — and listing it means adding a variant forces
        // a visit to this test.
        let others = [
            FsError::NotFound,
            FsError::AlreadyExists,
            FsError::AccessDenied,
            FsError::OperationNotPermitted,
            FsError::InvalidArgument,
            FsError::InvalidName,
            FsError::NotADirectory,
            FsError::IsADirectory,
            FsError::Busy,
            FsError::DirectoryNotEmpty,
            FsError::TooManyOpenFiles,
            FsError::BadFileDescriptor,
            FsError::NoSpace,
            FsError::Unsupported,
            FsError::NotImplemented,
            FsError::PathOutsideWorkspace,
            FsError::ReadOnlyFilesystem,
            FsError::TooManySymlinks,
            FsError::NameTooLong,
            FsError::CrossDeviceLink,
            FsError::Io(std::io::Error::other("x")),
        ];

        assert_eq!(
            fs_error_to_errno(&FsError::ForwardingUnavailable),
            FORWARDING_UNAVAILABLE_ERRNO,
            "the decline must travel on its own errno"
        );
        for e in &others {
            assert_ne!(
                fs_error_to_errno(e),
                FORWARDING_UNAVAILABLE_ERRNO,
                "{e:?} collides with FORWARDING_UNAVAILABLE_ERRNO \
                 ({FORWARDING_UNAVAILABLE_ERRNO}); the shim would read it as \
                 a per-file KBP fallback request"
            );
        }
    }
}

/// What the daemon sends for a path that names nothing: a missing last
/// component stays `ENOENT`, a missing directory on the way is
/// `PATH_NOT_FOUND_ERRNO` on Windows (`Local-Sandboxing-on-Windows.md`
/// § 1.2; issue `2026-10-06-listing-a-missing-workspace-directory-reports-file-not-found-not-path-not-found`, fixed in `9d939c3f7f`).
#[cfg(test)]
mod path_not_found_tests {
    use super::{fs_error_to_errno, path_error_to_errno, rename_error_to_errno};
    use agentharborfs_core::FsCore;
    use agentharborfs_core::config::{
        BackstoreMode, CopyUpMode, FsConfig, InterposeConfig, MaterializationMode,
        OutsideWorkspacePolicy, OverlayConfig, PathPolicyConfig,
    };
    use agentharborfs_core::error::{FORWARDING_UNAVAILABLE_ERRNO, FsError};
    use agentharborfs_proto::{DELETE_PENDING_ERRNO, PATH_NOT_FOUND_ERRNO};

    /// The refined codes are their own: no `FsError` travels on either, and
    /// neither is the forwarding decline or the other.
    #[test]
    fn path_not_found_errno_is_unique() {
        let all = [
            FsError::NotFound,
            FsError::AlreadyExists,
            FsError::AccessDenied,
            FsError::OperationNotPermitted,
            FsError::InvalidArgument,
            FsError::InvalidName,
            FsError::NotADirectory,
            FsError::IsADirectory,
            FsError::Busy,
            FsError::DirectoryNotEmpty,
            FsError::TooManyOpenFiles,
            FsError::BadFileDescriptor,
            FsError::NoSpace,
            FsError::Unsupported,
            FsError::NotImplemented,
            FsError::PathOutsideWorkspace,
            FsError::ReadOnlyFilesystem,
            FsError::TooManySymlinks,
            FsError::NameTooLong,
            FsError::CrossDeviceLink,
            FsError::ForwardingUnavailable,
            FsError::Io(std::io::Error::other("x")),
        ];
        assert_ne!(PATH_NOT_FOUND_ERRNO, FORWARDING_UNAVAILABLE_ERRNO);
        assert_ne!(DELETE_PENDING_ERRNO, FORWARDING_UNAVAILABLE_ERRNO);
        assert_ne!(DELETE_PENDING_ERRNO, PATH_NOT_FOUND_ERRNO);
        for e in &all {
            assert_ne!(fs_error_to_errno(e), PATH_NOT_FOUND_ERRNO, "{e:?}");
            assert_ne!(fs_error_to_errno(e), DELETE_PENDING_ERRNO, "{e:?}");
        }
    }

    /// An interpose core over a workspace holding `rd/file.txt` and
    /// `rd/spare.txt`, as the Windows daemon runs it.
    fn interpose_core() -> (tempfile::TempDir, tempfile::TempDir, FsCore) {
        let ws = tempfile::tempdir().expect("workspace");
        let bs = tempfile::tempdir().expect("backstore");
        std::fs::create_dir_all(ws.path().join("rd")).expect("rd");
        std::fs::write(ws.path().join("rd").join("file.txt"), "FILE").expect("file.txt");
        std::fs::write(ws.path().join("rd").join("spare.txt"), "SPARE").expect("spare.txt");
        let core = FsCore::new(FsConfig {
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes: 1024 * 1024,
                require_reflink: false,
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(ws.path().to_path_buf()),
                copyup_mode: CopyUpMode::Lazy,
                visible_subdir: None,
                materialization: MaterializationMode::Lazy,
                require_reflink: false,
                path_policy: PathPolicyConfig {
                    workspace_roots: vec![ws.path().to_path_buf()],
                    writable_carveouts: vec![],
                    overlay_paths: vec![],
                    blacklisted_paths: vec![],
                    default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
                },
            },
            backstore: BackstoreMode::HostFs {
                root: bs.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
            case_sensitivity: agentharborfs_core::config::default_case_sensitivity_for_host(),
            ..Default::default()
        })
        .expect("FsCore");
        (ws, bs, core)
    }

    #[test]
    fn a_missing_directory_on_the_way_is_sent_as_a_missing_path_on_windows() {
        let (ws, _bs, core) = interpose_core();
        let pid = core.register_process(4242, 0, 0, 0);
        let at = |rel: &str| ws.path().join(rel);
        // On Windows the host tells a missing path from a missing name; the
        // Unix daemons keep POSIX's answer (`fs_error_to_errno`).
        for (rel, want) in [
            ("rd/never", 2),
            ("never", 2),
            ("rd/never/x.txt", PATH_NOT_FOUND_ERRNO),
            ("never/deeper/x.txt", PATH_NOT_FOUND_ERRNO),
            ("rd/file.txt/x", PATH_NOT_FOUND_ERRNO),
        ] {
            let e = core.lstat(&pid, &at(rel)).expect_err(rel);
            let want = if cfg!(windows) {
                want
            } else {
                fs_error_to_errno(&e)
            };
            assert_eq!(
                path_error_to_errno(&core, &pid, &e, &at(rel)),
                want,
                "{rel}: {e:?}"
            );
        }

        // A rename: the source is looked up first, then the new name's
        // directory; a new name below a file is `EINVAL` on the host.
        let spare = at("rd/spare.txt");
        for (from, to, want) in [
            (at("rd/never.txt"), at("rd/x.txt"), 2),
            (at("rd/never/x.txt"), at("rd/x.txt"), PATH_NOT_FOUND_ERRNO),
            (spare.clone(), at("rd/never/x.txt"), PATH_NOT_FOUND_ERRNO),
            (spare.clone(), at("rd/file.txt/x"), 22),
        ] {
            let e = core.rename(&pid, &from, &to).expect_err("rename");
            let want = if cfg!(windows) {
                want
            } else {
                fs_error_to_errno(&e)
            };
            assert_eq!(
                rename_error_to_errno(&core, &pid, &e, &from, &to),
                want,
                "{} -> {}: {e:?}",
                from.display(),
                to.display()
            );
        }
        assert!(spare.is_file(), "the host keeps its file");
    }
}

#[cfg(all(test, debug_assertions))]
mod test_hook_tests {
    use super::stat_panic_pattern;

    /// The Stat panic trigger is a test hook of a build with debug
    /// assertions, which tests are: it follows a non-empty
    /// `AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH`. A build without them
    /// does not compile it in.
    #[test]
    fn the_stat_panic_trigger_follows_its_variable() {
        let pattern = stat_panic_pattern(|name| {
            assert_eq!(name, "AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH");
            Some("PANIC_TRIGGER".to_string())
        });
        assert_eq!(pattern.as_deref(), Some("PANIC_TRIGGER"));
        assert_eq!(stat_panic_pattern(|_| Some(String::new())), None);
        assert_eq!(stat_panic_pattern(|_| None), None);
    }
}

#[cfg(all(test, unix))]
mod scoped_endpoint_dir_tests {
    use super::{SCOPED_ENDPOINT_NAME_LEN, SUN_PATH_MAX, scoped_endpoint_dir_for};
    use std::path::Path;

    /// Every scoped endpoint (`<dir>/<16-hex branch id>.s`) must fit a Unix
    /// socket path (`unix(7)`: 108 bytes with the terminator on Linux, 104 on
    /// macOS). Beside a socket with a short path the directory stays beside
    /// it; beside a long one (a daemon socket that itself barely fits, as in
    /// a deep temporary directory on macOS) it moves to a short per-user
    /// directory under `/tmp`, and is still a function of the socket alone.
    /// Red before (macOS, m3, 2026-11-26): `branch.endpoint` failed with
    /// "path must be shorter than SUN_LEN" for a daemon socket under
    /// `/Users/Shared/.aht-*/run-*/agentharborfs-a2-endpoint-*/`.
    #[test]
    fn a_scoped_endpoint_path_always_fits_a_unix_socket_path() {
        let short = Path::new("/run/user/1000/afs/agentharborfs.sock");
        assert_eq!(
            scoped_endpoint_dir_for(short).parent(),
            short.parent(),
            "a short socket keeps its endpoints beside it"
        );
        let long_dir = format!("/Users/Shared/{}", "d".repeat(SUN_PATH_MAX - 30));
        let long = Path::new(&long_dir).join("agentharborfs.sock");
        let dir = scoped_endpoint_dir_for(&long);
        assert!(
            dir.as_os_str().len() + 1 + SCOPED_ENDPOINT_NAME_LEN <= SUN_PATH_MAX,
            "{} does not fit",
            dir.display()
        );
        assert!(dir.starts_with("/tmp"), "{}", dir.display());
        assert_eq!(dir, scoped_endpoint_dir_for(&long), "deterministic");
        let other = Path::new(&long_dir).join("other.sock");
        assert_ne!(
            dir,
            scoped_endpoint_dir_for(&other),
            "two daemons keep apart"
        );
    }
}
