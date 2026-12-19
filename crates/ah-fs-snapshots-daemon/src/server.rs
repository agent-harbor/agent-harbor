// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::fuse_manager::AgentHarborFsFuseManager;
use crate::interpose_manager::AgentHarborFsInterposeManager;
use crate::operations::{
    handle_btrfs_clone, handle_btrfs_delete, handle_btrfs_qgroup_show, handle_btrfs_snapshot,
    handle_mount_agentharborfs_fuse, handle_recover_agentharborfs_wedge, handle_reset_fskit,
    handle_status_agentharborfs_fuse, handle_status_agentharborfs_interpose,
    handle_unmount_agentharborfs_fuse, handle_unmount_agentharborfs_interpose,
    handle_zfs_clone_owned, handle_zfs_confirm_absent_exact, handle_zfs_create_owned,
    handle_zfs_delete_exact, handle_zfs_delete_owned, handle_zfs_list_snapshot,
    handle_zfs_list_snapshots, handle_zfs_renew_lease, handle_zfs_snapshot_owned,
    handle_zfs_unmount_exact, handle_zfs_unmount_owned,
};
use crate::supervisor_process::daemon_command;
use crate::types::{
    AgentHarborFsFuseMountRequest, AgentHarborFsInterposeMountHints,
    AgentHarborFsInterposeMountRequest, Request, Response,
};
use anyhow::{Result, anyhow};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, Interest};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::{Duration, Instant, timeout};
use tokio_stream::{StreamExt, wrappers::UnixListenerStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

fn decode_zfs_wire_target(bytes: Vec<u8>, field: &str) -> std::result::Result<String, String> {
    String::from_utf8(bytes).map_err(|_| format!("invalid UTF-8 {field}"))
}

#[cfg(target_os = "macos")]
use ah_sandbox_macos::{SbplBuilder, apply_builder};
#[cfg(target_os = "macos")]
use std::os::unix::io::{AsRawFd, FromRawFd};

/// The status a launched child's `ExitStatus` frame reports on the session
/// socket: the child's own exit code, or `128 + N` for a child killed by
/// signal `N` — the shell's convention, and the one the CLI applies to a
/// command it runs itself (`stand_in_exit_code` in `ah-cli`), so a
/// daemon-run command killed by a signal reports the same status as a
/// locally run one. `wait(2)` reports a child as either exited or signalled
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/wait.html>),
/// so the final `1` is unreachable in practice; it keeps the status a
/// failure rather than inventing one.
#[cfg(unix)]
fn session_exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

#[cfg(unix)]
fn lchown_socket_path(path: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::FileTypeExt;

    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_socket() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a Unix socket", path.display()),
        ));
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} contains an interior NUL byte", path.display()),
        )
    })?;
    // SAFETY: `c_path` is a valid NUL-terminated path. `lchown` changes the
    // socket pathname itself and does not follow a symlink that may have been
    // raced into place.
    let rc = unsafe { libc::lchown(c_path.as_ptr(), uid, gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
struct ReceivedFdGuard {
    fds: Vec<std::os::unix::io::RawFd>,
}

#[cfg(unix)]
impl ReceivedFdGuard {
    fn new(fds: Vec<std::os::unix::io::RawFd>) -> Self {
        Self { fds }
    }

    fn as_slice(&self) -> &[std::os::unix::io::RawFd] {
        &self.fds
    }

    fn extend(&mut self, fds: impl IntoIterator<Item = std::os::unix::io::RawFd>) {
        self.fds.extend(fds);
    }

    fn append(&mut self, other: &mut Self) {
        // Vec::append keeps both guards owning their respective descriptors if
        // allocation panics, and transfers ownership only after it succeeds.
        self.fds.append(&mut other.fds);
    }
}

#[cfg(unix)]
impl Drop for ReceivedFdGuard {
    fn drop(&mut self) {
        for fd in self.fds.drain(..) {
            // SAFETY: these descriptors were received via SCM_RIGHTS and are
            // owned by this process.  Child stdio uses duplicated descriptors,
            // so closing the originals here cannot invalidate the spawned
            // process, and it releases pipe write ends promptly for callers
            // waiting on EOF.
            unsafe {
                libc::close(fd);
            }
        }
    }
}

/// Receive one chunk of a client request together with the descriptors
/// passed with it as `SCM_RIGHTS`.
///
/// SECURITY (SEC-720): the daemon serves requests concurrently and spawns
/// children for some of them, so a descriptor received for one request must
/// never reach a child spawned for another: it would hand that child a
/// terminal, pipe or file of another (possibly another user's) request.
/// Every received descriptor is therefore close-on-exec from the moment it
/// exists in this process:
///
/// - Linux receives with `MSG_CMSG_CLOEXEC`, so the kernel installs the
///   descriptors close-on-exec atomically.
/// - Other Unix systems (macOS has no `MSG_CMSG_CLOEXEC`) set `FD_CLOEXEC`
///   on each descriptor right after `recvmsg`.
///
/// In addition, every child the daemon spawns (request workloads,
/// supervised transports and helper tools) is created with
/// `daemon_command` or `daemon_std_command` (`supervisor_process.rs`),
/// whose `pre_exec` hook marks every descriptor above 2 close-on-exec in
/// the child before `execve`.
#[cfg(unix)]
fn recv_request_chunk(
    fd: std::os::unix::io::RawFd,
    buf: &mut [u8],
) -> std::io::Result<(usize, ReceivedFdGuard)> {
    use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};
    use std::io::IoSliceMut;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = MsgFlags::MSG_CMSG_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = MsgFlags::empty();

    // `fd_count` is encoded as a u8 in the wire protocol. Sizing for its full
    // range keeps a malformed request from forcing MSG_CTRUNC and making
    // received descriptors uninspectable.
    let mut cmsg_space = nix::cmsg_space!([std::os::unix::io::RawFd; u8::MAX as usize]);
    let mut iov = [IoSliceMut::new(&mut *buf)];
    let msg =
        recvmsg::<()>(fd, &mut iov, Some(&mut cmsg_space), flags).map_err(std::io::Error::from)?;
    let bytes = msg.bytes;
    let mut batch = ReceivedFdGuard::new(Vec::new());
    for cmsg in msg.cmsgs().map_err(std::io::Error::from)? {
        if let ControlMessageOwned::ScmRights(fds) = cmsg {
            batch.extend(fds);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    for &received in batch.as_slice() {
        // SAFETY: `received` was just installed in this process by recvmsg
        // and is owned by `batch`; F_SETFD changes only its descriptor flags.
        // On failure `batch` closes every received descriptor.
        if unsafe { libc::fcntl(received, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok((bytes, batch))
}

/// Mark `fd` close-on-exec.
#[cfg(unix)]
fn set_fd_cloexec(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    // SAFETY: F_SETFD changes only the descriptor flags of `fd`; an invalid
    // descriptor yields -1 with errno set.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Mark both ends of a PTY pair the daemon allocated close-on-exec.
///
/// SECURITY (SEC-720): openpty(3) does not set close-on-exec; the master
/// lives as long as the session and neither end may reach a child spawned
/// for another request.
#[cfg(unix)]
fn mark_pty_cloexec(pty: &nix::pty::OpenptyResult) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;

    set_fd_cloexec(pty.master.as_raw_fd())?;
    set_fd_cloexec(pty.slave.as_raw_fd())
}

/// Duplicate a received descriptor for a child's stdio.
///
/// SECURITY (SEC-720): the copy is close-on-exec (`F_DUPFD_CLOEXEC`), so
/// a child spawned concurrently for another request cannot inherit it while
/// it waits in this request's `Command`. The child it is meant for still
/// gets it: in the child, std copies each stdio descriptor onto 0, 1 or 2
/// with `dup2`, and `dup2` clears `FD_CLOEXEC` on the target (std's own
/// stdio pipes rely on this, they are created close-on-exec too); a source
/// that already is 0, 1 or 2 is first moved above 2 by std. See `do_exec` and
/// `Stdio::to_child_stdio` in
/// <https://github.com/rust-lang/rust/blob/1.94.1/library/std/src/sys/process/unix/unix.rs>
/// and
/// <https://github.com/rust-lang/rust/blob/1.94.1/library/std/src/sys/process/unix/common.rs>;
/// tokio's `Command` hands its stdio to std's.
#[cfg(unix)]
fn duplicate_fd_for_child(
    fd: std::os::unix::io::RawFd,
) -> std::io::Result<std::os::unix::io::RawFd> {
    // SAFETY: F_DUPFD_CLOEXEC has no Rust-level aliasing requirements; it
    // returns a fresh descriptor or -1 with errno set.
    let duped = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duped < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(duped)
    }
}

/// The stdin, stdout and stderr of a child whose terminal is the PTY slave
/// `slave_fd`, which this takes ownership of: stdin is `slave_fd` itself,
/// stdout and stderr are close-on-exec copies of it
/// ([`duplicate_fd_for_child`]), so none of the three can reach a child
/// spawned concurrently for another request. On error every descriptor,
/// `slave_fd` included, is closed.
#[cfg(unix)]
fn pty_slave_stdio_for_child(
    slave_fd: std::os::unix::io::RawFd,
) -> std::io::Result<[std::fs::File; 3]> {
    use std::os::unix::io::FromRawFd;

    // SAFETY: the caller hands over ownership of `slave_fd`, and the copies
    // are fresh descriptors owned by nothing else; each is closed once, when
    // its `File` drops.
    let stdin = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let stdout = duplicate_fd_for_child(slave_fd)?;
    let stdout = unsafe { std::fs::File::from_raw_fd(stdout) };
    let stderr = duplicate_fd_for_child(slave_fd)?;
    let stderr = unsafe { std::fs::File::from_raw_fd(stderr) };
    Ok([stdin, stdout, stderr])
}

#[cfg(unix)]
fn duplicate_fds_for_child(
    fds: &[std::os::unix::io::RawFd],
    count: usize,
) -> std::io::Result<Vec<std::os::unix::io::RawFd>> {
    let mut out = Vec::with_capacity(count);
    for fd in fds.iter().take(count) {
        match duplicate_fd_for_child(*fd) {
            Ok(duped) => out.push(duped),
            Err(err) => {
                for duped in out {
                    // SAFETY: descriptors in `out` were created above.
                    unsafe {
                        libc::close(duped);
                    }
                }
                return Err(err);
            }
        }
    }
    Ok(out)
}

#[cfg(unix)]
fn chown_socket_path_to_parent_owner(socket_path: &Path) -> std::io::Result<Option<(u32, u32)>> {
    use std::os::unix::fs::MetadataExt;

    let Some(parent) = socket_path.parent() else {
        return Ok(None);
    };
    let dir_meta = std::fs::metadata(parent)?;
    let (uid, gid) = (dir_meta.uid(), dir_meta.gid());
    let sock_meta = std::fs::symlink_metadata(socket_path)?;
    if sock_meta.uid() == uid && sock_meta.gid() == gid {
        return Ok(None);
    }
    lchown_socket_path(socket_path, uid, gid)?;
    Ok(Some((uid, gid)))
}

/// Credentials of the peer process connected over the Unix socket
/// (from SO_PEERCRED).  Used by privileged operations like the btrfs
/// clone to chown the result back to the requesting user instead of
/// leaving root-owned files that the sandbox's user namespace would
/// see as `nobody`, and by [`authorize_requested_identity`] to decide
/// which identity a request may name.
#[derive(Debug, Clone, Copy)]
pub struct PeerCred {
    pub uid: u32,
    /// The peer's effective (primary) gid.
    pub gid: u32,
    /// The peer's supplementary groups, where the platform reports them
    /// (Linux `SO_PEERGROUPS`); empty otherwise.
    pub supplementary_gids: PeerGroups,
}

impl PeerCred {
    /// A peer known only by its uid and primary gid.
    pub const fn new(uid: u32, gid: u32) -> Self {
        Self {
            uid,
            gid,
            supplementary_gids: PeerGroups::EMPTY,
        }
    }

    /// The same peer, additionally holding `groups` as supplementary groups.
    /// Production code fills the groups from the socket instead; this is
    /// how tests describe a peer with supplementary groups.
    #[cfg(test)]
    pub fn with_supplementary_gids(mut self, groups: &[u32]) -> Self {
        self.supplementary_gids = PeerGroups::from_slice(groups);
        self
    }

    /// Whether the peer holds `gid`, as its primary or a reported
    /// supplementary group.
    pub fn holds_gid(&self, gid: u32) -> bool {
        self.gid == gid || self.supplementary_gids.contains(gid)
    }
}

/// A bounded, `Copy` set of a peer's supplementary group ids.
///
/// `PeerCred` is passed by value throughout the dispatcher, so the set is
/// stored inline. Linux allows up to `NGROUPS_MAX` (65536) groups; a peer
/// with more than [`PeerGroups::CAPACITY`] keeps only the first ones. That
/// can only make [`authorize_requested_identity`] refuse a group the peer
/// does hold, never accept one it does not.
#[derive(Debug, Clone, Copy)]
pub struct PeerGroups {
    gids: [u32; PeerGroups::CAPACITY],
    len: usize,
}

impl PeerGroups {
    /// How many supplementary groups are kept.
    pub const CAPACITY: usize = 64;
    /// No supplementary groups.
    pub const EMPTY: Self = Self {
        gids: [0; Self::CAPACITY],
        len: 0,
    };

    /// The first [`Self::CAPACITY`] entries of `groups`.
    // Only Linux reads supplementary groups from the socket; elsewhere the
    // binary target uses this from tests alone.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_slice(groups: &[u32]) -> Self {
        let mut set = Self::EMPTY;
        let len = groups.len().min(Self::CAPACITY);
        set.gids[..len].copy_from_slice(&groups[..len]);
        set.len = len;
        set
    }

    /// Whether `gid` is one of the kept groups.
    pub fn contains(&self, gid: u32) -> bool {
        self.gids[..self.len].contains(&gid)
    }
}

impl Default for PeerGroups {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// The supplementary groups of the process at the other end of `fd`, as the
/// kernel recorded them when it connected (`SO_PEERGROUPS`, Linux 4.13+; see
/// `socket(7)`, <https://man7.org/linux/man-pages/man7/socket.7.html>).
/// `None` when the kernel does not report them, in which case only the
/// primary gid authorises a group.
#[cfg(target_os = "linux")]
fn peer_supplementary_groups(fd: std::os::unix::io::RawFd) -> Option<PeerGroups> {
    let mut gids = [0 as libc::gid_t; PeerGroups::CAPACITY];
    let mut len = std::mem::size_of_val(&gids) as libc::socklen_t;
    // SAFETY: `fd` is a connected Unix socket owned by the caller for the
    // duration of the call; `gids`/`len` describe a writable buffer of `len`
    // bytes, and the kernel writes at most that many and stores the used
    // length back into `len`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERGROUPS,
            gids.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc == 0 {
        let count = (len as usize / std::mem::size_of::<libc::gid_t>()).min(gids.len());
        return Some(PeerGroups::from_slice(&gids[..count]));
    }
    // ERANGE: more groups than the buffer holds; `len` now holds the size
    // needed. Read them all once and keep the first CAPACITY (see
    // `PeerGroups`).
    if std::io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE) {
        return None;
    }
    let needed = len as usize / std::mem::size_of::<libc::gid_t>();
    let mut all = vec![0 as libc::gid_t; needed];
    let mut all_len = std::mem::size_of_val(all.as_slice()) as libc::socklen_t;
    // SAFETY: as above, with a buffer sized to the length the kernel asked for.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERGROUPS,
            all.as_mut_ptr().cast(),
            &mut all_len,
        )
    };
    if rc != 0 {
        return None;
    }
    let count = (all_len as usize / std::mem::size_of::<libc::gid_t>()).min(all.len());
    Some(PeerGroups::from_slice(&all[..count]))
}

/// Whether the daemon process itself holds `gid`, as its effective gid or a
/// supplementary group (`getgroups(2)`).
fn daemon_holds_gid(gid: u32) -> bool {
    // SAFETY: getegid() has no preconditions and cannot fail.
    if unsafe { libc::getegid() } == gid {
        return true;
    }
    // SAFETY: a zero-length call only returns the group count.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if count <= 0 {
        return false;
    }
    let mut groups = vec![0 as libc::gid_t; count as usize];
    // SAFETY: `groups` has room for exactly `count` entries.
    let filled = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    filled > 0 && groups[..filled as usize].contains(&gid)
}

/// A single-use elevation capability registered by the broker (Sudo-Broker M7).
///
/// The broker mints a random `decision_token` after policy + human approval and
/// registers it here, bound to the exact canonical command and target identity.
/// A later `RunElevated` request that presents the same token is authorized only
/// if its command + identity match the binding; the token is then consumed
/// (removed) so it can never authorize a second run. This resolves Open
/// Question 2 in `Sudo-Broker.md`: an in-daemon capability table keyed by token,
/// with no shared secret between broker and daemon.
#[derive(Debug, Clone)]
pub(crate) struct ElevationCapability {
    pub canonical_command: Vec<u8>,
    pub run_as_uid: u32,
    pub run_as_gid: u32,
    /// The kernel-reported uid of the peer that registered the token. A
    /// token is redeemed only if this is root or the daemon's own user
    /// (`elevation::registrant_may_arm`).
    pub registered_by_uid: u32,
}

/// In-memory, single-use capability table mapping a `decision_token` to the
/// elevation it authorizes. Validation consumes the matching entry.
#[derive(Default)]
pub(crate) struct DecisionTokenTable {
    entries: std::sync::Mutex<std::collections::HashMap<Vec<u8>, ElevationCapability>>,
}

impl DecisionTokenTable {
    /// Whether any registered token is still unconsumed. Tokens live only in
    /// memory, so a daemon that exits while one is outstanding would make the
    /// approved elevation impossible to run; the idle-exit predicate waits for
    /// it. A poisoned lock answers `true`, so the daemon errs toward staying
    /// up.
    pub(crate) fn has_unconsumed(&self) -> bool {
        self.unconsumed_count() > 0
    }

    /// How many registered tokens are unconsumed. A poisoned lock counts as
    /// one, so [`Self::has_unconsumed`] keeps erring toward staying up.
    pub(crate) fn unconsumed_count(&self) -> usize {
        self.entries.lock().map(|map| map.len()).unwrap_or(1)
    }

    /// Register (or overwrite) a token binding.
    pub(crate) fn register(&self, token: Vec<u8>, cap: ElevationCapability) {
        if let Ok(mut map) = self.entries.lock() {
            map.insert(token, cap);
        }
    }

    /// Validate and CONSUME a token. Returns `Ok(())` only when the token is
    /// present and its binding matches the presented command + identity; the
    /// entry is removed on any lookup so a token is single-use even when the
    /// command/identity mismatch (defense against replay probing).
    pub(crate) fn validate_and_consume(
        &self,
        token: &[u8],
        canonical_command: &[u8],
        run_as_uid: u32,
        run_as_gid: u32,
    ) -> std::result::Result<(), String> {
        if token.is_empty() {
            return Err("RunElevated refused: empty decision_token".to_string());
        }
        let cap = {
            let mut map =
                self.entries.lock().map_err(|_| "decision-token table poisoned".to_string())?;
            map.remove(token)
        };
        match cap {
            None => {
                Err("RunElevated refused: unknown or already-consumed decision_token".to_string())
            }
            Some(cap) => {
                if cap.canonical_command != canonical_command {
                    return Err(
                        "RunElevated refused: decision_token does not authorize this command"
                            .to_string(),
                    );
                }
                if cap.run_as_uid != run_as_uid || cap.run_as_gid != run_as_gid {
                    return Err(
                        "RunElevated refused: decision_token does not authorize this identity"
                            .to_string(),
                    );
                }
                if !crate::elevation::registrant_may_arm(cap.registered_by_uid) {
                    return Err(
                        "RunElevated refused: decision_token was not registered by root or the \
                         daemon's own user"
                            .to_string(),
                    );
                }
                Ok(())
            }
        }
    }
}

/// Decide whether a connected peer may name `requested_uid`/`requested_gid`
/// in `request_name`: the identity the daemon will chown results to, spawn a
/// process as, or bind an elevation capability to.
///
/// This is the single authorisation of every request that names an identity
/// (`specs/Sandboxing/Privileged-Daemon.md` § "Requested identities are
/// authorised against the peer"): `LaunchAgentHarborFsSandbox`,
/// `RegisterDecisionToken`, `MountAgentHarborFsFuse`,
/// `MountAgentHarborFsInterpose` and `MountAgentHarborFsInterposeWithHints`.
///
/// SECURITY contract:
///
/// * A peer authenticated as `root` (uid 0) may name any identity. Root
///   could already act as anyone directly, so this is not an escalation.
/// * Any other peer may name only its own uid, and only a gid it holds
///   (its primary gid or a reported supplementary group). Requests for a
///   different uid are rejected, including the common attack pattern of
///   asking for uid 0 when the daemon itself runs as root, and so are
///   requests pairing the peer's uid with a group it does not hold.
/// * If peer credentials could not be captured (for example because
///   `getpeereid`/`SO_PEERCRED` failed on this platform), the only
///   identity the daemon will act as is its own effective uid with a gid
///   the daemon process holds, again to forbid escalation through an
///   unverifiable peer.
///
/// Returning `Err(_)` causes the dispatcher to respond with an error
/// message and skip the request entirely, before any filesystem change.
pub(crate) fn authorize_requested_identity(
    request_name: &str,
    requested_uid: u32,
    requested_gid: u32,
    peer_cred: Option<PeerCred>,
) -> std::result::Result<(), String> {
    match peer_cred {
        Some(p) if p.uid == 0 => Ok(()),
        Some(p) if p.uid != requested_uid => Err(format!(
            "{request_name} refused: peer uid {} cannot request uid {requested_uid}",
            p.uid
        )),
        Some(p) if !p.holds_gid(requested_gid) => Err(format!(
            "{request_name} refused: peer uid {} (gid {}) does not hold requested gid \
             {requested_gid}",
            p.uid, p.gid
        )),
        Some(_) => Ok(()),
        None => {
            // No verifiable peer identity. Only allow the daemon's own
            // identity (i.e. no privilege change relative to the daemon
            // process itself).
            // SAFETY: geteuid() has no preconditions and cannot fail.
            let daemon_uid = unsafe { libc::geteuid() };
            if requested_uid != daemon_uid {
                return Err(format!(
                    "{request_name} refused: peer credentials unavailable and requested uid \
                     {requested_uid} does not match daemon euid {daemon_uid}"
                ));
            }
            if !daemon_holds_gid(requested_gid) {
                return Err(format!(
                    "{request_name} refused: peer credentials unavailable and requested gid \
                     {requested_gid} is not held by the daemon"
                ));
            }
            Ok(())
        }
    }
}

/// Authorise the identity a request names ([`authorize_requested_identity`])
/// and log a refusal. Returns the error response to send when the identity
/// is refused, `None` when the request may proceed.
fn refuse_unauthorized_identity(
    request_name: &str,
    requested_uid: u32,
    requested_gid: u32,
    peer_cred: Option<PeerCred>,
) -> Option<Response> {
    let msg = authorize_requested_identity(request_name, requested_uid, requested_gid, peer_cred)
        .err()?;
    warn!(
        operation = "requested_identity_denied",
        request = request_name,
        requested_uid,
        requested_gid,
        peer_uid = ?peer_cred.map(|c| c.uid),
        peer_gid = ?peer_cred.map(|c| c.gid),
        reason = %msg,
        "Rejected request naming an identity the peer does not hold"
    );
    Some(Response::error(msg))
}

/// Log and answer a request whose path lies outside the caller's per-user
/// root, or is reached through a symlink (`containment`). The answer is boxed
/// so the `Result`s carrying it stay small (`clippy::result_large_err`).
fn refuse_uncontained_path(
    request_name: &str,
    requested_uid: u32,
    peer_cred: Option<PeerCred>,
    error: &dyn std::fmt::Display,
) -> Box<Response> {
    warn!(
        operation = "request_path_refused",
        request = request_name,
        requested_uid,
        peer_uid = ?peer_cred.map(|c| c.uid),
        reason = %error,
        "Rejected a request path outside the caller's per-user root"
    );
    Box::new(Response::error(format!("{request_name} refused: {error}")))
}

/// Confirm the daemon can actually assume `requested_uid` for a `RunElevated`
/// child. A daemon running as root may run as any identity; otherwise it can
/// only run as its own euid. This keeps the unprivileged test path working
/// (target == daemon euid) while ensuring a non-root daemon never claims to run
/// as root just because a (separately validated) token was presented.
pub(crate) fn authorize_elevated_identity(requested_uid: u32) -> std::result::Result<(), String> {
    // SAFETY: geteuid() has no preconditions and cannot fail.
    let daemon_uid = unsafe { libc::geteuid() };
    if daemon_uid == 0 || requested_uid == daemon_uid {
        Ok(())
    } else {
        Err(format!(
            "RunElevated refused: daemon (euid {}) cannot run as uid {}",
            daemon_uid, requested_uid
        ))
    }
}

fn canonical_command_from_argv_bytes(argv: &[Vec<u8>]) -> std::result::Result<Vec<u8>, String> {
    if argv.is_empty() {
        return Err("argv is empty".to_string());
    }

    let parts = argv
        .iter()
        .map(|part| String::from_utf8(part.clone()).map_err(|e| format!("invalid argv: {e}")))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    shlex::try_join(parts.iter().map(|s| s.as_str()))
        .map(|s| s.into_bytes())
        .map_err(|e| format!("failed to canonicalize argv: {e}"))
}

const SANDBOX_CHROOT_STAGING_ENV: &str = "AH_SANDBOX_CHROOT_STAGING";
const SANDBOX_CHROOT_STAGING_DIR: &str = "ah-sandbox-chroot";
const SANDBOX_CHROOT_ENTRY_PREFIX: &str = "sandbox-";
const RUN_ELEVATED_ARG0_ENV: &str = "AH_RUN_ELEVATED_ARG0";

/// Env var pointing at one or more colon-separated absolute paths that the
/// daemon will accept as legitimate roots for `SetMountpointZfs` mountpoint
/// arguments. The default staging root [`DEFAULT_ZFS_MOUNT_ROOT`] is always
/// implicitly included so legitimate clone mountpoint requests keep working.
const ZFS_MOUNT_ROOTS_ENV: &str = "AH_FS_SNAPSHOTS_ZFS_MOUNT_ROOTS";
const DEFAULT_ZFS_MOUNT_ROOT: &str = "/tmp/ah-zfs-clones";

fn default_sandbox_chroot_staging_root() -> PathBuf {
    PathBuf::from("/tmp").join(SANDBOX_CHROOT_STAGING_DIR)
}

fn sandbox_chroot_staging_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(path) = std::env::var_os(SANDBOX_CHROOT_STAGING_ENV).map(PathBuf::from) {
        if path.is_absolute() {
            roots.push(path);
        }
    }

    let default_root = default_sandbox_chroot_staging_root();
    if !roots.iter().any(|root| root == &default_root) {
        roots.push(default_root);
    }

    roots
}

fn zfs_mount_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(value) = std::env::var_os(ZFS_MOUNT_ROOTS_ENV) {
        for entry in std::env::split_paths(&value) {
            if entry.is_absolute() {
                roots.push(entry);
            }
        }
    }

    let default_root = PathBuf::from(DEFAULT_ZFS_MOUNT_ROOT);
    if !roots.iter().any(|root| root == &default_root) {
        roots.push(default_root);
    }

    roots
}

/// Authorize an externally-supplied `SetMountpointZfs` mountpoint argument.
///
/// A privileged daemon must never accept attacker-controlled mountpoint paths
/// like `/etc/sudoers.d`, `/root`, `/boot`, or `/` because mounting a
/// peer-writable ZFS clone over those locations is a local privilege
/// escalation: the peer can shadow root-owned configuration with content they
/// fully control. The previous implementation only validated the dataset name
/// against the allowlist and passed the mountpoint to `mkdir -p`, `zfs set
/// mountpoint=...` and `zfs mount` without any check.
///
/// This authorizer enforces the mountpoint trust boundary the same way
/// [`authorize_chroot_cleanup_path`] enforces the chroot staging boundary:
///
/// * Reject empty / relative paths and any path containing `..`.
/// * Canonicalize the path (best-effort, since the leaf may not yet exist) and
///   require the canonical form to live under one of the configured ZFS mount
///   roots (default [`DEFAULT_ZFS_MOUNT_ROOT`], overridable via
///   [`ZFS_MOUNT_ROOTS_ENV`]). Resolving symlinks before the prefix check stops
///   an attacker from pre-planting a symlink inside the staging dir that
///   escapes back to a sensitive system path.
pub(crate) fn authorize_zfs_mountpoint_against_roots(
    mountpoint: &str,
    roots: &[PathBuf],
) -> std::result::Result<PathBuf, String> {
    if mountpoint.is_empty() {
        return Err("ZFS mountpoint is empty".to_string());
    }
    let requested = std::path::Path::new(mountpoint);
    if !requested.is_absolute() {
        return Err(format!(
            "ZFS mountpoint '{}' must be an absolute path",
            mountpoint
        ));
    }
    if requested.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!(
            "ZFS mountpoint '{}' contains a '..' component; parent-directory traversal is not allowed",
            mountpoint
        ));
    }

    let canonical_requested = canonicalize_best_effort(requested);

    for root in roots {
        let canonical_root = canonicalize_best_effort(root);
        if canonical_requested.starts_with(&canonical_root) && canonical_requested != canonical_root
        {
            return Ok(canonical_requested);
        }
    }

    Err(format!(
        "ZFS mountpoint '{mountpoint}' must be a path strictly under one of: [{}] \
         (override the allowlist via {ZFS_MOUNT_ROOTS_ENV})",
        roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
    ))
}

/// Convenience wrapper that consults the env-driven [`zfs_mount_roots`]
/// allowlist. Used by the request dispatcher to keep the call site terse.
pub(crate) fn authorize_zfs_mountpoint(mountpoint: &str) -> std::result::Result<PathBuf, String> {
    authorize_zfs_mountpoint_against_roots(mountpoint, &zfs_mount_roots())
}

pub(crate) fn authorize_chroot_cleanup_path(path: &Path) -> std::result::Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("chroot path must be absolute".to_string());
    }

    let canonical_path = path
        .canonicalize()
        .map_err(|err| format!("chroot path must exist and canonicalize: {err}"))?;

    let file_name = canonical_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "chroot path must end in a valid directory name".to_string())?;
    if !file_name.starts_with(SANDBOX_CHROOT_ENTRY_PREFIX) {
        return Err(format!(
            "chroot path basename must start with '{SANDBOX_CHROOT_ENTRY_PREFIX}'"
        ));
    }

    for root in sandbox_chroot_staging_roots() {
        let Ok(canonical_root) = root.canonicalize() else {
            continue;
        };
        if canonical_path.starts_with(&canonical_root) {
            return Ok(canonical_path);
        }
    }

    Err(format!(
        "chroot path must be under {} or {}",
        SANDBOX_CHROOT_STAGING_ENV,
        default_sandbox_chroot_staging_root().display()
    ))
}

// SSZ encoding/decoding functions for daemon communication
fn encode_ssz(data: &impl ssz::Encode) -> Vec<u8> {
    data.as_ssz_bytes()
}

fn decode_ssz<T: ssz::Decode>(data: &[u8]) -> Result<T> {
    T::from_ssz_bytes(data).map_err(|e| anyhow!("SSZ decode error: {:?}", e))
}

/// Tracks active sandbox sessions for cleanup and graceful shutdown.
#[derive(Clone)]
pub struct ActiveSessions {
    /// Set of active child process IDs.
    pids: Arc<Mutex<HashSet<u32>>>,
    /// Map of child PID to chroot path for cleanup.
    chroot_paths: Arc<Mutex<std::collections::HashMap<u32, PathBuf>>>,
}

impl ActiveSessions {
    pub fn new() -> Self {
        Self {
            pids: Arc::new(Mutex::new(HashSet::new())),
            chroot_paths: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Register a new session.
    #[allow(dead_code)] // Used on macOS only (handle_launch_agentharborfs_sandbox)
    pub async fn register(&self, pid: u32, chroot_path: Option<PathBuf>) {
        self.pids.lock().await.insert(pid);
        if let Some(path) = chroot_path {
            match authorize_chroot_cleanup_path(&path) {
                Ok(path) => {
                    self.chroot_paths.lock().await.insert(pid, path);
                }
                Err(err) => {
                    warn!(
                        operation = "chroot_tracking_rejected",
                        pid = %pid,
                        chroot_path = %path.display(),
                        reason = %err,
                        "Refusing to track unsafe chroot cleanup path"
                    );
                }
            }
        }
        debug!(operation = "session_registered", pid = %pid, "Active session registered");
    }

    /// Unregister a session and clean up its chroot directory.
    pub async fn unregister(&self, pid: u32) {
        self.pids.lock().await.remove(&pid);
        if let Some(chroot_path) = self.chroot_paths.lock().await.remove(&pid) {
            // Clean up chroot directory in background - don't block on failures
            tokio::spawn(async move {
                if let Err(e) = tokio::fs::remove_dir_all(&chroot_path).await {
                    warn!(
                        operation = "chroot_cleanup_failed",
                        pid = %pid,
                        chroot_path = %chroot_path.display(),
                        error = %e,
                        "Failed to clean up chroot directory (will retry later)"
                    );
                } else {
                    info!(
                        operation = "chroot_cleanup_success",
                        pid = %pid,
                        chroot_path = %chroot_path.display(),
                        "Cleaned up chroot directory"
                    );
                }
            });
        }
        debug!(operation = "session_unregistered", pid = %pid, "Active session unregistered");
    }

    /// Get count of active sessions.
    pub async fn count(&self) -> usize {
        self.pids.lock().await.len()
    }

    /// Get all active PIDs.
    pub async fn get_pids(&self) -> Vec<u32> {
        self.pids.lock().await.iter().copied().collect()
    }

    /// Wait for active sandbox sessions, then terminate any that outlive the
    /// grace period. Socket and stdin transports share this cleanup path so a
    /// daemon exit cannot detach a session merely because requests arrived on
    /// stdin rather than a Unix socket.
    pub async fn shutdown(&self, wait_limit: Duration) -> Result<()> {
        let active_count = self.count().await;
        if active_count == 0 {
            return Ok(());
        }

        info!(
            operation = "shutdown_wait_sessions",
            active_sessions = active_count,
            ?wait_limit,
            "Waiting for active sandbox sessions to complete"
        );

        let deadline = Instant::now() + wait_limit;
        while self.count().await > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let pids = self.get_pids().await;
        if pids.is_empty() {
            info!(
                operation = "shutdown_sessions_completed",
                "All active sandbox sessions completed gracefully"
            );
            return Ok(());
        }

        warn!(
            operation = "shutdown_kill_remaining_sessions",
            remaining_sessions = pids.len(),
            "Session grace period expired; killing remaining processes"
        );

        let mut errors = Vec::new();
        for pid in pids {
            // SAFETY: every PID in this set was obtained from a child spawned
            // and registered by this daemon. SIGKILL has no pointer or memory
            // safety requirements.
            if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    errors.push(format!("failed to kill sandbox session {pid}: {error}"));
                }
            } else {
                info!(
                    operation = "shutdown_kill_session",
                    pid, "Killed remaining sandbox session"
                );
            }
            self.unregister(pid).await;
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }
}

impl Default for ActiveSessions {
    fn default() -> Self {
        Self::new()
    }
}

/// Where the server's listening socket came from, which decides who owns
/// the socket path and how the daemon may be replaced
/// (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon Replacement").
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListenerOrigin {
    /// A service manager passed it (systemd socket activation). The manager
    /// owns the path, so shutdown leaves it, and idle exit replaces the
    /// daemon.
    ServiceManager,
    /// The daemon bound it. The daemon owns the path, and idle re-exec is
    /// the only way to replace it without refusing connections.
    SelfBound,
    /// The daemon's previous image left it open across `execve` (idle
    /// re-exec). The daemon owns the path, as if it had bound it.
    Reexec,
}

impl ListenerOrigin {
    fn service_manager_owns_socket(self) -> bool {
        self == Self::ServiceManager
    }
}

/// How often a pending replacement re-checks the idle predicate.
const REPLACEMENT_CHECK_EVERY: Duration = Duration::from_secs(1);

pub struct DaemonServer {
    socket_path: PathBuf,
    listener: Option<UnixListener>,
    state: Arc<DaemonState>,
    active_sessions: ActiveSessions,
    client_tasks: JoinSet<()>,
    shutdown: CancellationToken,
    /// Who owns the socket path (a service manager's is not removed on
    /// shutdown).
    listener_origin: ListenerOrigin,
    /// Exit after this long without live work (see [`Self::with_idle_exit_after`]).
    idle_exit_after: Option<Duration>,
    /// Set when [`Self::run`] returned because the daemon went idle.
    exited_idle: bool,
    /// Set by SIGHUP when idle re-exec is enabled (see
    /// [`Self::with_replacement`]).
    replacement: Option<crate::replacement::ReplacementRequest>,
    /// The listener [`Self::run`] handed back to be kept open across the
    /// exec, when it returned for a replacement.
    replacement_listener: Option<std::os::unix::net::UnixListener>,
    /// Reports a request that live work holds: deferred, pending, overdue
    /// past the deadline (see [`Self::with_replacement_reporter`]).
    replacement_reporter: crate::replacement::ReplacementReporter,
}

impl DaemonServer {
    /// Create a server from a pre-existing listener (e.g., systemd socket activation).
    /// Skips socket creation and permission setup since systemd owns the socket lifecycle.
    pub fn from_listener(
        listener: UnixListener,
        socket_path: PathBuf,
        state: Arc<DaemonState>,
    ) -> Self {
        info!(operation = "start_server", socket_path = %socket_path.display(), "Daemon using pre-existing listener (socket activation)");
        Self {
            socket_path,
            listener: Some(listener),
            state,
            active_sessions: ActiveSessions::new(),
            client_tasks: JoinSet::new(),
            shutdown: CancellationToken::new(),
            listener_origin: ListenerOrigin::ServiceManager,
            idle_exit_after: None,
            exited_idle: false,
            replacement: None,
            replacement_listener: None,
            replacement_reporter: Default::default(),
        }
    }

    /// Create a server on the listener the daemon's previous image left open
    /// when it re-executed itself (idle re-exec). The daemon owns the socket
    /// path, as one that bound it does: shutdown removes it, and the daemon
    /// may be replaced again.
    pub fn from_reexec_listener(
        listener: UnixListener,
        socket_path: PathBuf,
        state: Arc<DaemonState>,
    ) -> Self {
        info!(operation = "start_server", socket_path = %socket_path.display(), "Daemon using the listener of its previous image (idle re-exec)");
        Self {
            listener_origin: ListenerOrigin::Reexec,
            ..Self::from_listener(listener, socket_path, state)
        }
    }

    pub fn new(socket_path: PathBuf, state: Arc<DaemonState>) -> Result<Self> {
        debug!(operation = "server_new", socket_path = %socket_path.display(), "Initializing daemon server");

        // Ensure socket directory exists
        if let Some(parent) = socket_path.parent() {
            debug!(operation = "server_create_socket_dir", parent_path = %parent.display(), "Creating socket directory");
            std::fs::create_dir_all(parent)?;
            debug!(operation = "server_socket_dir_created", parent_path = %parent.display(), "Socket directory created successfully");
        }

        // Remove existing socket if it exists
        if socket_path.exists() {
            debug!(operation = "server_remove_stale_socket", socket_path = %socket_path.display(), "Removing existing socket file");
            std::fs::remove_file(&socket_path)?;
            debug!(operation = "server_stale_socket_removed", socket_path = %socket_path.display(), "Existing socket file removed");
        }

        debug!(operation = "server_bind_socket", socket_path = %socket_path.display(), "Binding Unix socket listener");
        let listener = UnixListener::bind(&socket_path)?;
        debug!(operation = "server_socket_bound", socket_path = %socket_path.display(), "Unix socket listener bound successfully");

        // Socket permissions: restrict to owner+group, never world.
        //
        // SECURITY: this socket exposes privileged operations (the macOS
        // sandbox trampoline `LaunchAgentHarborFsSandbox` accepts arbitrary
        // argv/uid/gid and runs them as whatever uid the request asks
        // for). When the daemon is installed as the macOS LaunchDaemon
        // it runs as root (see `electron-app/build-resources/daemons/
        // com.agentharbor.daemon.plist`), so a world-writable socket is
        // a local privilege escalation: any user account could send a
        // `LaunchAgentHarborFsSandbox{ uid: 0, apply_seatbelt: false,
        // apply_chroot: false, argv: [...] }` request and have the
        // root daemon execute it.
        //
        // 0o660 keeps the legitimate "tests/clients run as the same
        // user as the daemon" workflow (the previous justification for
        // 0o666) — within a single uid + primary group the socket is
        // still reachable. It also keeps the macOS LaunchDaemon usable
        // for `wheel` group members (operators with admin rights) while
        // shutting out unprivileged user accounts.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            debug!(operation = "server_set_socket_permissions", socket_path = %socket_path.display(), "Setting socket permissions to 0o660");
            let mut perms = std::fs::metadata(&socket_path)?.permissions();
            perms.set_mode(0o660);
            std::fs::set_permissions(&socket_path, perms)?;
            debug!(operation = "server_socket_permissions_set", socket_path = %socket_path.display(), permissions = "0o660", "Socket permissions set successfully");

            // Hand the socket to the user who owns its runtime directory.
            //
            // The daemon is launched as root (it needs root for ZFS/Btrfs
            // snapshot operations and chowns operation results back to the
            // requesting user — see the module docs and `clone_into`). But the
            // socket lives in the launching user's runtime dir
            // (e.g. /run/user/<uid>/agentharborfsd/...), and with 0o660 a root:root
            // socket is unreachable by that user: every client call — including
            // the start script's readiness `ping` — fails with EACCES, so the
            // daemon "never becomes ready" despite running fine.
            //
            // Chown the socket to match its parent directory's owner so the
            // unprivileged launcher can connect. This is the natural boundary:
            // the per-user runtime dir is itself mode 0700, so group-reachability
            // never widens access beyond that user. When the socket dir is
            // root-owned (macOS LaunchDaemon / a system-wide daemon) the parent
            // owner is root and this is a no-op, preserving existing behavior.
            // SECURITY: change ownership of the bound socket path with
            // `lchown`, not `chown`. The privileged daemon must never follow a
            // symlink planted at `socket_path` and chown an attacker-chosen file
            // to the runtime-dir owner. We verify the path is a Unix socket
            // before lchowning it, and lchown itself does not follow symlinks.
            match chown_socket_path_to_parent_owner(&socket_path) {
                Ok(Some((uid, gid))) => {
                    debug!(operation = "server_socket_chown", socket_path = %socket_path.display(), uid, gid, "Socket ownership set to runtime-dir owner");
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(operation = "server_socket_chown_failed", socket_path = %socket_path.display(), error = %err, "Failed to chown socket to runtime-dir owner; unprivileged clients may be unable to connect");
                }
            }
        }

        info!(operation = "start_server", socket_path = %socket_path.display(), "Daemon listening on socket");
        debug!(operation = "server_init_complete", socket_path = %socket_path.display(), "Daemon server initialization completed");

        Ok(Self {
            socket_path,
            listener: Some(listener),
            state,
            active_sessions: ActiveSessions::new(),
            client_tasks: JoinSet::new(),
            shutdown: CancellationToken::new(),
            listener_origin: ListenerOrigin::SelfBound,
            idle_exit_after: None,
            exited_idle: false,
            replacement: None,
            replacement_listener: None,
            replacement_reporter: Default::default(),
        })
    }

    /// Exit [`Self::run`] once the daemon has had no live work for `period`.
    ///
    /// This is how an upgraded package replaces the daemon without stopping
    /// it (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon
    /// Replacement"): under socket activation the service manager keeps the
    /// socket and starts the unit's current binary on the next connection.
    /// A daemon that bound its own socket has no one to hand connections to,
    /// so it ignores the setting and says so.
    pub fn with_idle_exit_after(mut self, period: Option<Duration>) -> Self {
        match period {
            Some(period) if !self.listener_origin.service_manager_owns_socket() => {
                warn!(
                    operation = "idle_exit_disabled",
                    ?period,
                    "Ignoring --idle-exit-after: the daemon bound its own socket, so exiting would leave clients nothing to connect to"
                );
                self.idle_exit_after = None;
            }
            period => self.idle_exit_after = period,
        }
        self
    }

    /// Whether the last [`Self::run`] ended because the daemon went idle.
    pub fn exited_idle(&self) -> bool {
        self.exited_idle
    }

    /// Where the listening socket came from.
    pub fn listener_origin(&self) -> ListenerOrigin {
        self.listener_origin
    }

    /// Enable idle re-exec: once `request` is pending and the daemon has no
    /// live work, [`Self::run`] stops accepting and returns, leaving the
    /// listener in [`Self::take_replacement_listener`] for the exec
    /// (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec").
    ///
    /// A service manager that owns the socket replaces the daemon by idle
    /// exit instead, and a re-exec would ignore a changed unit, so there the
    /// request is dropped and the daemon says so.
    pub fn with_replacement(
        mut self,
        request: Option<crate::replacement::ReplacementRequest>,
    ) -> Self {
        match request {
            Some(_) if self.listener_origin.service_manager_owns_socket() => {
                warn!(
                    operation = "replace_via_disabled",
                    reason = "socket activation",
                    "Ignoring --replace-via: a service manager owns the socket, so idle exit replaces the daemon"
                );
                self.replacement = None;
            }
            request => self.replacement = request,
        }
        self
    }

    /// Report a request that live work holds with `reporter`: its deadline,
    /// its status file and the launcher whose `--version` names the activated
    /// version (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec",
    /// "Deadline"). Without it, the default reporter logs only, with the
    /// 24-hour deadline.
    pub fn with_replacement_reporter(
        mut self,
        reporter: crate::replacement::ReplacementReporter,
    ) -> Self {
        self.replacement_reporter = reporter;
        self
    }

    /// Keep the `failed` state after a replacement failed with `reason`. The
    /// caller clears the request afterwards, so the next one retries.
    pub fn report_replacement_failed(&mut self, reason: &str) {
        if let Some(request) = &self.replacement {
            self.replacement_reporter.failed(request, reason);
        }
    }

    /// The replacement request [`Self::run`] honours, if idle re-exec is
    /// enabled.
    pub fn replacement_request(&self) -> Option<&crate::replacement::ReplacementRequest> {
        self.replacement.as_ref()
    }

    /// The listener the last [`Self::run`] returned for a replacement, so it
    /// can be prepared for `execve`.
    pub fn take_replacement_listener(&mut self) -> Option<std::os::unix::net::UnixListener> {
        self.replacement_listener.take()
    }

    /// Serve again on `listener` after a replacement failed, so that the old
    /// image keeps accepting on the same socket.
    pub fn resume_with_listener(&mut self, listener: UnixListener) {
        self.listener = Some(listener);
    }

    /// Whether a pending replacement may proceed now. While live work holds
    /// it, the reporter logs `replacement_deferred` once per request, keeps
    /// the pending state, and reports the request as overdue past the
    /// deadline, without ever forcing it.
    async fn replacement_ready(&mut self) -> bool {
        let Some(request) = self.replacement.clone() else {
            return false;
        };
        if !request.is_pending() {
            self.replacement_reporter.reset();
            return false;
        }
        if self.is_idle().await {
            return true;
        }
        let live_work = self.live_work().await;
        self.replacement_reporter.held(&request, &live_work).await;
        false
    }

    /// Everything that holds the daemon, by kind and count: the client
    /// connections and spawned children this server tracks, then the live
    /// work in [`DaemonState`].
    async fn live_work(&self) -> Vec<crate::replacement::LiveWork> {
        use crate::replacement::LiveWork;
        let mut live_work = Vec::new();
        let clients = self.client_tasks.len();
        if clients > 0 {
            live_work.push(LiveWork::new("client connection", clients));
        }
        let children = self.active_sessions.count().await;
        if children > 0 {
            live_work.push(LiveWork::new("sandbox or elevated child process", children));
        }
        live_work.extend(self.state.live_work().await);
        live_work
    }

    /// The idle-exit predicate: no open client connection, no spawned child
    /// still registered, and no live work in [`DaemonState`].
    async fn is_idle(&self) -> bool {
        // Client handlers are the only source of new state, so check them
        // last: once there are none, nothing above can change until the
        // accept loop runs again.
        self.active_sessions.count().await == 0
            && !self.state.has_live_work().await
            && self.client_tasks.is_empty()
    }

    pub async fn run(&mut self) -> Result<()> {
        debug!(operation = "server_run_start", "Starting server run loop");
        let listener = self.listener.take().ok_or_else(|| anyhow!("Server not initialized"))?;
        let mut stream = UnixListenerStream::new(listener);
        debug!(
            operation = "server_listener_stream_created",
            "UnixListenerStream created successfully"
        );

        info!(
            operation = "server_running",
            "AH filesystem snapshots daemon started. Press Ctrl+C to stop."
        );

        // Reap AgentHarborFS FUSE residue a previous daemon's host left behind
        // (dead `ENOTCONN` mounts and non-terminal runtime status): the
        // supervisor's own cleanup cannot run once its daemon is gone, so a
        // startup sweep is the only thing that clears an orphaned mount before
        // it accumulates across restarts. Only provably dead, unowned mounts
        // are touched (see `fuse_manager::reap_stale_agentharborfs_mounts`).
        crate::fuse_manager::reap_stale_agentharborfs_mounts().await;

        // Idle-exit clock. Check a few times per period, so the daemon exits
        // within about a quarter period of becoming eligible.
        let idle_exit_after = self.idle_exit_after;
        let idle_check_every = idle_exit_after
            .map(|period| (period / 4).clamp(Duration::from_millis(20), Duration::from_secs(30)))
            .unwrap_or(Duration::from_secs(3600));
        let mut idle_tick = tokio::time::interval(idle_check_every);
        idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut idle_since: Option<Instant> = None;
        let started = Instant::now();
        self.exited_idle = false;

        // Idle re-exec: wake on the request, and re-check once a second while
        // live work holds it.
        let replacement = self.replacement.clone();
        let mut replacement_tick = tokio::time::interval(REPLACEMENT_CHECK_EVERY);
        replacement_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut replace_now = false;

        let mut connection_count = 0;
        loop {
            tokio::select! {
                () = async {
                    match &replacement {
                        Some(request) => request.notified().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if self.replacement_ready().await {
                        replace_now = true;
                        break;
                    }
                }
                _ = replacement_tick.tick(), if replacement.is_some() => {
                    if self.replacement_ready().await {
                        replace_now = true;
                        break;
                    }
                }
                _ = idle_tick.tick(), if idle_exit_after.is_some() => {
                    let period = idle_exit_after.unwrap_or_default();
                    if !self.is_idle().await {
                        idle_since = None;
                        continue;
                    }
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() < period {
                        continue;
                    }
                    // The listener is not polled again on this path, so no new
                    // client reaches this process: connections that arrive now
                    // wait in the kernel backlog of the socket the service
                    // manager owns, and the next instance accepts them.
                    // Re-check after stopping, as the spec requires.
                    if !self.is_idle().await {
                        idle_since = None;
                        continue;
                    }
                    info!(
                        operation = "idle_exit",
                        version = env!("CARGO_PKG_VERSION"),
                        idle_for_secs = since.elapsed().as_secs(),
                        idle_exit_after_secs = period.as_secs(),
                        ran_for_secs = started.elapsed().as_secs(),
                        total_connections = connection_count,
                        "No live work for the idle period; exiting so socket activation starts the current binary"
                    );
                    self.exited_idle = true;
                    break;
                }
                next_stream = stream.next() => {
                    let Some(next_stream) = next_stream else {
                        break;
                    };
                    idle_since = None;
                    connection_count += 1;
                    match next_stream {
                        Ok(socket) => {
                            debug!(operation = "server_accept_connection", connection_count = %connection_count, "Accepted new client connection, spawning handler");
                            let state = self.state.clone();
                            let active_sessions = self.active_sessions.clone();
                            let shutdown = self.shutdown.clone();
                            let connection_id = connection_count;
                            self.client_tasks.spawn(async move {
                                if let Err(error) =
                                    handle_client(state, socket, active_sessions, shutdown).await
                                {
                                    error!(operation = "handle_client", error = %error, connection_count = %connection_id, "Error handling client");
                                } else {
                                    debug!(operation = "handle_client", connection_count = %connection_id, "Client connection handled successfully");
                                }
                            });
                        }
                        Err(error) => {
                            warn!(operation = "accept_connection", error = %error, connection_count = %connection_count, "Error accepting connection");
                        }
                    }
                }
                task_result = self.client_tasks.join_next(), if !self.client_tasks.is_empty() => {
                    if let Some(Err(join_error)) = task_result {
                        error!(operation = "handle_client_join", error = %join_error, "Client handler task failed");
                    }
                }
            }
        }

        if replace_now {
            // The accept future was dropped when the select above chose a
            // replacement branch, so nothing has been accepted since the
            // predicate held, and the only path to new live work is that
            // accept loop. Hand the listener back for the exec.
            let listener = stream.into_inner().into_std()?;
            info!(
                operation = "replacement_ready",
                version = env!("CARGO_PKG_VERSION"),
                ran_for_secs = started.elapsed().as_secs(),
                total_connections = connection_count,
                "No live work; stopped accepting to replace the daemon's image"
            );
            self.replacement_listener = Some(listener);
            return Ok(());
        }

        debug!(operation = "server_run_loop_exit", total_connections = %connection_count, "Server run loop exited");
        Ok(())
    }

    async fn drain_client_tasks(&mut self, wait_limit: Duration, errors: &mut Vec<String>) -> bool {
        timeout(wait_limit, async {
            while let Some(task_result) = self.client_tasks.join_next().await {
                if let Err(join_error) = task_result {
                    if !join_error.is_cancelled() {
                        // Store errors in the caller-owned accumulator as soon
                        // as they are observed. If a later task makes this
                        // drain time out, cancellation must not discard errors
                        // from tasks that were already joined.
                        errors.push(format!("client handler task failed: {join_error}"));
                    }
                }
            }
        })
        .await
        .is_ok()
    }

    pub async fn shutdown(mut self) -> Result<()> {
        info!(operation = "shutdown", "Shutting down daemon");
        debug!(operation = "shutdown_cleanup", socket_path = %self.socket_path.display(), "Starting shutdown cleanup");

        self.state.begin_shutdown();
        self.shutdown.cancel();

        let mut errors = Vec::new();
        const CLIENT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
        const CLIENT_ABORT_TIMEOUT: Duration = Duration::from_secs(1);

        let mut clients_drained = self.drain_client_tasks(CLIENT_DRAIN_TIMEOUT, &mut errors).await;
        if !clients_drained {
            warn!(
                operation = "shutdown_wait_active_clients",
                remaining = self.client_tasks.len(),
                "Client handlers are still processing requests; waiting for active sessions before aborting them"
            );
        }

        if let Err(error) = self.active_sessions.shutdown(Duration::from_secs(30)).await {
            errors.push(format!("failed to stop active sandbox sessions: {error}"));
        }

        if !clients_drained {
            clients_drained = self.drain_client_tasks(CLIENT_DRAIN_TIMEOUT, &mut errors).await;
        }
        if !clients_drained {
            let remaining = self.client_tasks.len();
            warn!(
                operation = "shutdown_abort_clients",
                remaining, "Client handlers did not drain before timeout; aborting them"
            );
            self.client_tasks.abort_all();
            if !self.drain_client_tasks(CLIENT_ABORT_TIMEOUT, &mut errors).await {
                errors.push(format!(
                    "{} client handler task(s) remained after abort timeout",
                    self.client_tasks.len()
                ));
            }
        }

        if let Err(error) = self.state.shutdown_agentharborfs_transports().await {
            errors.push(error.to_string());
        }

        // Remove the socket file (unless managed by systemd). This remains a
        // best-effort final step even when a transport or client task failed,
        // so stale control sockets cannot survive a partial shutdown.
        if self.listener_origin.service_manager_owns_socket() {
            debug!(operation = "shutdown_skip_socket_removal", socket_path = %self.socket_path.display(), "Skipping socket removal (externally managed)");
        } else if self.socket_path.exists() {
            debug!(operation = "shutdown_remove_socket", socket_path = %self.socket_path.display(), "Removing socket file");
            match std::fs::remove_file(&self.socket_path) {
                Ok(()) => {
                    debug!(operation = "shutdown_socket_removed", socket_path = %self.socket_path.display(), "Socket file removed successfully");
                }
                Err(error) => errors.push(format!(
                    "failed to remove daemon socket {}: {error}",
                    self.socket_path.display()
                )),
            }
        } else {
            debug!(operation = "shutdown_socket_not_found", socket_path = %self.socket_path.display(), "Socket file not found during shutdown");
        }

        if errors.is_empty() {
            debug!(
                operation = "shutdown_complete",
                "Daemon shutdown completed successfully"
            );
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }
}

async fn handle_client(
    state: Arc<DaemonState>,
    mut socket: UnixStream,
    active_sessions: ActiveSessions,
    shutdown: CancellationToken,
) -> Result<()> {
    let session_id = ah_logging::correlation_id();

    info!(
        "SESSION_ID_LOGGING: ah-fs-snapshots-daemon generated session_id={}",
        session_id
    );

    debug!(
        operation = "handle_client",
        session_id = %session_id,
        "Handling new client connection"
    );

    use std::os::unix::io::AsRawFd;

    // Capture peer credentials before any reads. Used by privileged
    // operations (e.g. btrfs clone) to chown the result back to the
    // requesting user — without this, the daemon's systemd unit (which
    // strips SUDO_USER) leaves clones owned by root, and the sandbox's
    // user namespace sees them as `nobody` and blocks writes.
    //
    // SECURITY: also used by the macOS sandbox trampoline
    // (`LaunchAgentHarborFsSandbox`) to refuse uid escalation requests
    // (request.uid must equal peer uid unless the peer is itself
    // root). Without this check, any local user able to connect to
    // the daemon socket could ask the root daemon to spawn a
    // process as uid 0.
    #[cfg(target_os = "linux")]
    let peer_cred: Option<PeerCred> = {
        use nix::sys::socket::{getsockopt, sockopt};
        match getsockopt(&socket, sockopt::PeerCredentials) {
            Ok(cred) => {
                debug!(
                    operation = "handle_client_peer_cred",
                    session_id = %session_id,
                    peer_uid = cred.uid(),
                    peer_gid = cred.gid(),
                    peer_pid = cred.pid(),
                    "Captured peer credentials from socket"
                );
                use std::os::unix::io::AsRawFd;
                let peer = PeerCred::new(cred.uid(), cred.gid());
                // Without the supplementary groups only the primary gid
                // authorises a group, which refuses more, never less.
                Some(match peer_supplementary_groups(socket.as_raw_fd()) {
                    Some(groups) => PeerCred {
                        supplementary_gids: groups,
                        ..peer
                    },
                    None => peer,
                })
            }
            Err(e) => {
                warn!(
                    operation = "handle_client_peer_cred_failed",
                    session_id = %session_id,
                    error = %e,
                    "Failed to read peer credentials; privileged ops will fall back to SUDO_USER env"
                );
                None
            }
        }
    };
    // macOS exposes peer credentials via `getpeereid(2)` rather than
    // SO_PEERCRED. We capture them here so the sandbox trampoline can
    // enforce "request.uid must match the peer" before exec'ing.
    #[cfg(target_os = "macos")]
    let peer_cred: Option<PeerCred> = {
        use std::os::unix::io::AsRawFd;
        let fd = socket.as_raw_fd();
        let mut peer_uid: libc::uid_t = libc::uid_t::MAX;
        let mut peer_gid: libc::gid_t = libc::gid_t::MAX;
        // SAFETY: `fd` is owned by `socket`, valid for the duration of
        // the call. The kernel writes the credentials into the out
        // params; we only read them on success.
        let rc = unsafe { libc::getpeereid(fd, &mut peer_uid as *mut _, &mut peer_gid as *mut _) };
        if rc == 0 {
            debug!(
                operation = "handle_client_peer_cred",
                session_id = %session_id,
                peer_uid = peer_uid,
                peer_gid = peer_gid,
                "Captured peer credentials from socket"
            );
            // getpeereid(2) reports no supplementary groups.
            Some(PeerCred::new(peer_uid, peer_gid))
        } else {
            let err = std::io::Error::last_os_error();
            warn!(
                operation = "handle_client_peer_cred_failed",
                session_id = %session_id,
                error = %err,
                "Failed to read peer credentials via getpeereid; refusing to authorize uid escalation later"
            );
            None
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let peer_cred: Option<PeerCred> = None;

    let mut received_fds = ReceivedFdGuard::new(Vec::new());
    let mut initial_bytes: Vec<u8> = Vec::new();
    // Capture any SCM_RIGHTS file descriptors that travel with the request's
    // first bytes. A plain `read` does NOT retrieve ancillary data, so the FDs
    // can only be obtained via `recvmsg` here, before the byte-stream reader
    // below consumes them.
    //
    // The recvmsg must not give up on the first `EAGAIN`: under load the client
    // can connect before its `sendmsg` lands. `try_io` couples the raw syscall
    // to Tokio's readiness cache, clearing false-positive readiness only when
    // recvmsg itself reports WouldBlock. Falling back to a plain read after an
    // arbitrary deadline is not safe: it can consume the attached bytes while
    // silently discarding SCM_RIGHTS that arrive with them.
    {
        let mut buf = vec![0u8; 8192];
        loop {
            tokio::select! {
                result = socket.readable() => {
                    result.map_err(|error| anyhow!(
                        "failed waiting for daemon client request readiness: {error}"
                    ))?;
                }
                _ = shutdown.cancelled() => {
                    debug!(operation = "handle_client_cancelled", session_id = %session_id, "Cancelled idle client while awaiting request data");
                    return Ok(());
                }
            }

            let recv_result = socket.try_io(Interest::READABLE, || {
                recv_request_chunk(socket.as_raw_fd(), &mut buf[..])
            });

            match recv_result {
                Ok((bytes, mut batch)) => {
                    received_fds.append(&mut batch);
                    initial_bytes.extend_from_slice(&buf[..bytes]);
                    // `bytes == 0` is a clean EOF (client closed without
                    // sending a request); the regular decoder below will
                    // report that incomplete frame consistently.
                    break;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    return Err(anyhow!("failed to receive daemon client request: {error}"));
                }
            }
        }
    }

    let (reader, mut writer) = socket.split();
    let mut reader = BufReader::new(reader);

    debug!(operation = "handle_client_read_request", session_id = %session_id, "Reading request from client");

    // Read length-prefixed binary SSZ request: [4-byte BE length][SSZ bytes]
    let request_bytes = {
        let mut buf = initial_bytes;

        // Ensure we have at least 4 bytes for the length prefix.
        while buf.len() < 4 {
            let mut byte = [0u8; 1];
            tokio::select! {
                result = reader.read_exact(&mut byte) => {
                    result?;
                }
                _ = shutdown.cancelled() => {
                    debug!(operation = "handle_client_cancelled", session_id = %session_id, "Cancelled idle client while reading request header");
                    return Ok(());
                }
            }
            buf.push(byte[0]);
        }

        let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let header_data = buf[4..].to_vec();

        let remaining = len.saturating_sub(header_data.len());
        let mut body = header_data;
        if remaining > 0 {
            let mut rest = vec![0u8; remaining];
            tokio::select! {
                result = reader.read_exact(&mut rest) => {
                    result?;
                }
                _ = shutdown.cancelled() => {
                    debug!(operation = "handle_client_cancelled", session_id = %session_id, "Cancelled idle client while reading request body");
                    return Ok(());
                }
            }
            body.extend_from_slice(&rest);
        }
        body.truncate(len);
        body
    };

    if request_bytes.is_empty() {
        debug!(operation = "handle_client_client_disconnected", session_id = %session_id, "Client disconnected without sending data");
        return Ok(());
    }

    debug!(operation = "handle_client_request_received", session_id = %session_id, bytes_read = %request_bytes.len(), "Received binary SSZ request");
    let request: Request = decode_ssz(&request_bytes)?;
    debug!(operation = "handle_client_request_parsed", session_id = %session_id, "Request parsed successfully");

    // Process the request
    debug!(operation = "handle_client_process_request", session_id = %session_id, "Processing request through daemon state");
    let response = state
        .process_request_owned(
            request,
            session_id.clone(),
            received_fds,
            active_sessions,
            peer_cred,
        )
        .await;
    debug!(operation = "handle_client_request_processed", session_id = %session_id, "Request processed successfully");

    // Encode response as length-prefixed binary SSZ.
    debug!(operation = "handle_client_encode_response", session_id = %session_id, "Encoding response as SSZ bytes");
    let response_bytes = encode_ssz(&response);
    let len_bytes = (response_bytes.len() as u32).to_be_bytes();
    debug!(operation = "handle_client_response_encoded", session_id = %session_id, response_len = %response_bytes.len(), "Response encoded as binary SSZ");

    // Write response: [4-byte BE length][SSZ bytes]
    debug!(operation = "handle_client_write_response", session_id = %session_id, "Writing response to client");
    tokio::select! {
        result = async {
            writer.write_all(&len_bytes).await?;
            writer.write_all(&response_bytes).await?;
            writer.flush().await
        } => result?,
        _ = shutdown.cancelled() => {
            debug!(operation = "handle_client_cancelled", session_id = %session_id, "Skipped response write during daemon shutdown");
            return Ok(());
        }
    }
    debug!(operation = "handle_client_response_sent", session_id = %session_id, bytes_written = %(4 + response_bytes.len()), "Response sent to client successfully");

    debug!(
        operation = "handle_client",
        session_id = %session_id,
        "Handled client request successfully"
    );

    Ok(())
}

pub struct DaemonState {
    fuse_manager: Arc<AgentHarborFsFuseManager>,
    interpose_manager: Arc<AgentHarborFsInterposeManager>,
    shutting_down: AtomicBool,
    log_level: String,
    log_to_file: bool,
    log_dir: std::path::PathBuf,
    allowed_zfs_datasets: Vec<String>,
    allowed_btrfs_paths: Vec<String>,
    /// When true, snapshot/clone/destroy operations are permitted on any
    /// dataset/path even with no allowlist configured. This is the
    /// historic "default-open" behaviour and is only safe for the test
    /// daemon, behind its per-user socket. It is set only in a dev-test build
    /// ([`DaemonBuild`]): the daemon binary decides it from `--unrestricted`
    /// or dev mode ([`startup_default_open`]), and
    /// [`DaemonState::new_with_options`] refuses it in a production build
    /// ([`honoured_unrestricted`]).
    ///
    /// WITHOUT this flag and WITHOUT an allowlist, `validate_*` fails
    /// CLOSED: every operation is rejected so a root daemon can never be
    /// coaxed into destroying/cloning an arbitrary host dataset.
    unrestricted: bool,
    /// Sudo-Broker M7 single-use elevation capability table (decision tokens).
    decision_tokens: DecisionTokenTable,
    /// Serialize owned ZFS allocation, renewal, and teardown. In particular a
    /// renewal that validated a target cannot race deletion between validation
    /// and `zfs set`, and deletion cannot race an in-flight replay adoption.
    zfs_mutations: Mutex<()>,
    /// The base of the per-user roots (`containment`): every mount point,
    /// runtime directory and socket path a request names must lie under
    /// `<base>/<uid>` of the uid it runs as.
    user_root_base: std::path::PathBuf,
}

impl DaemonState {
    pub fn new(
        log_level: String,
        log_to_file: bool,
        log_dir: std::path::PathBuf,
        allowed_zfs_datasets: Vec<String>,
        allowed_btrfs_paths: Vec<String>,
    ) -> Self {
        // Preserve the historic signature: callers that don't thread the
        // unrestricted flag get dev-mode-derived default-open behaviour
        // (dev mode in a dev-test build => unrestricted; otherwise fail
        // closed unless an allowlist is configured). `new_with_options` is
        // the explicit entry point for the daemon binary.
        Self::new_with_options(
            log_level,
            log_to_file,
            log_dir,
            allowed_zfs_datasets,
            allowed_btrfs_paths,
            dev_mode_in_this_build(),
        )
    }

    /// Like [`Self::new`] but with an explicit `unrestricted` opt-in, which
    /// only a dev-test build ([`DaemonBuild`]) honours. A production build
    /// refuses it, logs the refusal and fails closed, so a library embedder
    /// cannot build the default-open state that the daemon binary refuses to
    /// start with.
    pub fn new_with_options(
        log_level: String,
        log_to_file: bool,
        log_dir: std::path::PathBuf,
        allowed_zfs_datasets: Vec<String>,
        allowed_btrfs_paths: Vec<String>,
        unrestricted: bool,
    ) -> Self {
        Self::new_unchecked(
            log_level,
            log_to_file,
            log_dir,
            allowed_zfs_datasets,
            allowed_btrfs_paths,
            honoured_unrestricted(DaemonBuild::CURRENT, unrestricted),
        )
    }

    /// [`Self::new_with_options`] without the build gate, for this crate's
    /// unit tests of the dev-test behaviour, which run in either build.
    #[cfg(test)]
    pub(crate) fn new_any_build(
        log_level: String,
        log_to_file: bool,
        log_dir: std::path::PathBuf,
        allowed_zfs_datasets: Vec<String>,
        allowed_btrfs_paths: Vec<String>,
        unrestricted: bool,
    ) -> Self {
        Self::new_unchecked(
            log_level,
            log_to_file,
            log_dir,
            allowed_zfs_datasets,
            allowed_btrfs_paths,
            unrestricted,
        )
    }

    /// The state exactly as asked: the callers above decide `unrestricted`.
    fn new_unchecked(
        log_level: String,
        log_to_file: bool,
        log_dir: std::path::PathBuf,
        allowed_zfs_datasets: Vec<String>,
        allowed_btrfs_paths: Vec<String>,
        unrestricted: bool,
    ) -> Self {
        // Normalize btrfs paths by stripping trailing slashes
        let allowed_btrfs_paths: Vec<String> = allowed_btrfs_paths
            .into_iter()
            .map(|p| p.trim_end_matches('/').to_string())
            .collect();

        if !allowed_zfs_datasets.is_empty() {
            info!(
                operation = "dataset_restriction",
                allowed_zfs_datasets = ?allowed_zfs_datasets,
                "ZFS dataset restrictions enabled"
            );
        }
        if !allowed_btrfs_paths.is_empty() {
            info!(
                operation = "dataset_restriction",
                allowed_btrfs_paths = ?allowed_btrfs_paths,
                "Btrfs path restrictions enabled"
            );
        }

        if unrestricted && allowed_zfs_datasets.is_empty() && allowed_btrfs_paths.is_empty() {
            warn!(
                operation = "dataset_restriction",
                "Daemon running UNRESTRICTED with no allowlist: snapshot/clone/destroy \
                 operations are permitted on any dataset/path. Only safe for the test \
                 daemon behind a trusted per-user socket (dev mode / explicit \
                 --unrestricted, dev-test build only)."
            );
        }

        Self {
            fuse_manager: Arc::new(AgentHarborFsFuseManager::with_log_level(log_level.clone())),
            interpose_manager: Arc::new(AgentHarborFsInterposeManager::new()),
            shutting_down: AtomicBool::new(false),
            log_level,
            log_to_file,
            log_dir,
            allowed_zfs_datasets,
            allowed_btrfs_paths,
            unrestricted,
            decision_tokens: DecisionTokenTable::default(),
            zfs_mutations: Mutex::new(()),
            user_root_base: crate::containment::user_root_base_from_env(),
        }
    }

    pub fn fuse_manager(&self) -> &AgentHarborFsFuseManager {
        &self.fuse_manager
    }

    pub fn interpose_manager(&self) -> &AgentHarborFsInterposeManager {
        &self.interpose_manager
    }

    /// Prevent newly decoded requests from starting while the server drains
    /// handlers and tears down transports. The listener is closed separately;
    /// this flag covers clients that connected just before shutdown began.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
    }

    /// Whether the daemon holds work that would be lost if it exited now: a
    /// live AgentHarborFS FUSE mount host or interpose supervisor, an
    /// unconsumed elevation decision token, or a shutdown already in progress.
    ///
    /// Client connections and spawned sandbox/elevated children are tracked
    /// by [`DaemonServer`], which combines them with this answer into the
    /// idle-exit predicate (specs/Daemon-Hot-Upgrades.md, "Privileged
    /// Snapshot Daemon Replacement"). ZFS leases are deliberately absent: they
    /// live in ZFS user properties and survive a restart.
    pub async fn has_live_work(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
            || self.decision_tokens.has_unconsumed()
            || self.fuse_manager.has_live_mount().await
            || self.interpose_manager.has_live_session().await
    }

    /// The live work [`Self::has_live_work`] sees, by kind and count, for
    /// the reports that say what holds a replacement.
    pub async fn live_work(&self) -> Vec<crate::replacement::LiveWork> {
        use crate::replacement::LiveWork;
        let mut live_work = Vec::new();
        if self.shutting_down.load(Ordering::Acquire) {
            live_work.push(LiveWork::new("shutdown in progress", 1));
        }
        let tokens = self.decision_tokens.unconsumed_count();
        if tokens > 0 {
            live_work.push(LiveWork::new("unconsumed elevation decision token", tokens));
        }
        let mounts = self.fuse_manager.live_mount_count().await;
        if mounts > 0 {
            live_work.push(LiveWork::new("AgentHarborFS FUSE mount host", mounts));
        }
        let supervisors = self.interpose_manager.live_session_count().await;
        if supervisors > 0 {
            live_work.push(LiveWork::new(
                "AgentHarborFS interpose supervisor",
                supervisors,
            ));
        }
        live_work
    }

    /// Stop both AgentHarborFS transports, attempting each cleanup independently.
    ///
    /// FUSE and interpose supervisors own different children and runtime
    /// directories, so concurrent teardown both shortens shutdown and ensures
    /// one failure never prevents the other transport from being cleaned up.
    pub async fn shutdown_agentharborfs_transports(&self) -> Result<()> {
        let (fuse_result, interpose_result) = tokio::join!(
            self.fuse_manager.unmount(b""),
            self.interpose_manager.unmount()
        );
        let mut errors = Vec::new();
        if let Err(error) = fuse_result {
            errors.push(format!("failed to unmount AgentHarborFS FUSE: {error}"));
        }
        if let Err(error) = interpose_result {
            errors.push(format!(
                "failed to unmount AgentHarborFS interpose: {error}"
            ));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }

    pub fn log_level(&self) -> &str {
        &self.log_level
    }

    pub fn log_to_file(&self) -> bool {
        self.log_to_file
    }

    pub fn log_dir(&self) -> &std::path::Path {
        &self.log_dir
    }

    /// Check if a ZFS dataset name is allowed by the configured restrictions.
    ///
    /// A dataset is allowed if it equals an allowed prefix, or starts with an
    /// allowed prefix followed by `@` (snapshot), `/` (child dataset), or `-`
    /// (clone/branch — the ZFS provider names clones as `{dataset}-ah_clone_{id}`).
    fn validate_zfs_dataset(&self, dataset: &str) -> Result<(), String> {
        // ZFS dataset names are NOT filesystem paths, but they are
        // structured by `/` components. A `..` component, an absolute
        // leading `/`, or out-of-charset bytes have no legitimate meaning
        // and are the lexical-bypass vector (e.g. `pool/ok/../../rpool`),
        // so reject them outright BEFORE any prefix check — regardless of
        // whether an allowlist is configured.
        if let Err(msg) = validate_zfs_dataset_name(dataset) {
            warn!(
                operation = "dataset_name_rejected",
                dataset = %dataset,
                reason = %msg,
                "Rejected malformed ZFS dataset name"
            );
            return Err(msg);
        }

        if self.allowed_zfs_datasets.is_empty() {
            // No allowlist: fail closed unless a dev-test build opted into
            // unrestricted mode.
            if self.unrestricted {
                return Ok(());
            }
            return Err(unrestricted_required_msg(
                DaemonBuild::CURRENT,
                "ZFS dataset",
                dataset,
            ));
        }

        for allowed in &self.allowed_zfs_datasets {
            if dataset == allowed
                || dataset.starts_with(&format!("{}@", allowed))
                || dataset.starts_with(&format!("{}/", allowed))
                || dataset.starts_with(&format!("{}-", allowed))
            {
                return Ok(());
            }
        }

        warn!(
            operation = "dataset_restriction_denied",
            dataset = %dataset,
            allowed = ?self.allowed_zfs_datasets,
            "Rejected ZFS operation on restricted dataset"
        );

        Err(format!(
            "Dataset restriction: ZFS dataset '{}' is not within any allowed dataset. \
             Allowed dataset prefixes: [{}].\n\n{}{}",
            dataset,
            self.allowed_zfs_datasets.join(", "),
            allowlist_guidance(AllowlistKind::Zfs, dev_mode_in_this_build()),
            removing_flags_guidance(DaemonBuild::CURRENT),
        ))
    }

    /// Validate an allocating filesystem target.
    ///
    /// Snapshot and clone operations intentionally accept `@` and the
    /// provider's sibling `-ah_clone_*` convention. A plain filesystem create
    /// is narrower: it may allocate only a strict child of an allowlisted
    /// dataset. This prevents a peer from turning a create request into a new
    /// sibling filesystem merely because other ZFS operations allow clone
    /// names there.
    fn validate_zfs_child_dataset(&self, dataset: &str) -> Result<(), String> {
        self.validate_zfs_dataset(dataset)?;
        if dataset.contains('@') {
            return Err(format!(
                "ZFS filesystem create target {dataset:?} must not contain a snapshot suffix"
            ));
        }
        if self.allowed_zfs_datasets.is_empty() {
            return Ok(());
        }
        if self
            .allowed_zfs_datasets
            .iter()
            .any(|allowed| dataset.starts_with(&format!("{allowed}/")))
        {
            Ok(())
        } else {
            Err(format!(
                "ZFS filesystem create target {dataset:?} must be a strict child of an allowed dataset"
            ))
        }
    }

    /// Check if a Btrfs path is allowed by the configured restrictions.
    ///
    /// A path is allowed if it equals an allowed prefix, or starts with an
    /// allowed prefix followed by `/`.
    /// Validate a Btrfs path against the allowlist and return the canonical
    /// path that was checked: the handlers act on exactly that path, opened
    /// with no symlink in it (SEC-351), never on the request's
    /// literal path resolved again later.
    fn validate_btrfs_path(&self, path: &str) -> Result<PathBuf, String> {
        // SECURITY: the previous lexical `starts_with` check let
        // `/allowed/../../etc` slip through and then ran
        // `btrfs subvolume delete/snapshot` (as root) on the traversed
        // real path. Reject any `..` component outright, then canonicalize
        // and re-check containment against the canonicalized allowed
        // prefixes so a symlinked component cannot widen the boundary.
        let requested = std::path::Path::new(path);
        if requested.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            warn!(
                operation = "btrfs_path_rejected",
                path = %path,
                reason = "contains '..' component",
                "Rejected Btrfs path with parent-dir traversal"
            );
            return Err(format!(
                "Btrfs path '{}' contains a '..' component; parent-directory traversal is not allowed.",
                path
            ));
        }

        if self.allowed_btrfs_paths.is_empty() {
            // No allowlist: fail closed unless a dev-test build opted into
            // unrestricted mode.
            if self.unrestricted {
                return Ok(canonicalize_best_effort(requested));
            }
            return Err(unrestricted_required_msg(
                DaemonBuild::CURRENT,
                "Btrfs path",
                path,
            ));
        }

        // Canonicalize the requested path (resolving symlinks + `.`) and
        // compare against canonicalized allowed prefixes. Fall back to the
        // lexical value only when the target does not yet exist (e.g. a
        // not-yet-created clone destination); in that case the `..`
        // rejection above already blocks the traversal vector and we
        // canonicalize the parent to re-anchor containment.
        let canon_requested = canonicalize_best_effort(requested);

        for allowed in &self.allowed_btrfs_paths {
            let allowed_path = std::path::Path::new(allowed);
            let canon_allowed = canonicalize_best_effort(allowed_path);
            if canon_requested == canon_allowed || canon_requested.starts_with(&canon_allowed) {
                return Ok(canon_requested);
            }
        }

        warn!(
            operation = "dataset_restriction_denied",
            path = %path,
            allowed = ?self.allowed_btrfs_paths,
            "Rejected Btrfs operation on restricted path"
        );

        Err(format!(
            "Dataset restriction: Btrfs path '{}' is not within any allowed path. \
             Allowed path prefixes: [{}].\n\n{}{}",
            path,
            self.allowed_btrfs_paths.join(", "),
            allowlist_guidance(AllowlistKind::Btrfs, dev_mode_in_this_build()),
            removing_flags_guidance(DaemonBuild::CURRENT),
        ))
    }

    pub async fn process_request(
        &self,
        request: Request,
        session_id: String,
        fds: Vec<std::os::unix::io::RawFd>,
        active_sessions: ActiveSessions,
        peer_cred: Option<PeerCred>,
    ) -> Response {
        self.process_request_owned(
            request,
            session_id,
            ReceivedFdGuard::new(fds),
            active_sessions,
            peer_cred,
        )
        .await
    }

    /// Time the daemon-observed cost of a request and report it at `debug`
    /// (`duration_ms`).
    ///
    /// This is the other half of the client's `daemon_request` line: it excludes
    /// the socket round trip but includes the wait for the ZFS mutation fence,
    /// so a request that was slow because it queued behind another teardown is
    /// distinguishable from one whose `zfs` command was slow.
    ///
    /// The wrapper does not touch the response or the ordering of anything
    /// inside the dispatch, and a rejected or failed request is reported with
    /// its duration as well.
    async fn process_request_owned(
        &self,
        request: Request,
        session_id: String,
        fds: ReceivedFdGuard,
        active_sessions: ActiveSessions,
        peer_cred: Option<PeerCred>,
    ) -> Response {
        // Payload-free, and captured before the request is consumed.
        let kind = request.kind();
        let started = std::time::Instant::now();
        let response = self
            .dispatch_request_owned(request, session_id, fds, active_sessions, peer_cred)
            .await;
        debug!(
            component = "ah-fs-snapshots-daemon",
            operation = "process_request",
            request = kind,
            duration_ms = started.elapsed().as_millis() as u64,
            outcome = if matches!(response, Response::Error(_)) {
                "error"
            } else {
                "ok"
            },
            "Request processed"
        );
        response
    }

    async fn dispatch_request_owned(
        &self,
        request: Request,
        session_id: String,
        fds: ReceivedFdGuard,
        active_sessions: ActiveSessions,
        peer_cred: Option<PeerCred>,
    ) -> Response {
        // A request may attach SCM_RIGHTS even when its variant does not use
        // them or is rejected before dispatch. Establish ownership before any
        // early return or await so cancellation and validation errors close
        // every descriptor deterministically.
        if self.shutting_down.load(Ordering::Acquire) {
            return Response::error("daemon is shutting down".to_string());
        }
        info!(operation = "process_request", request = ?request, "Processing request");

        match request {
            Request::Ping(_) => Response::success(),
            Request::ListZfsSnapshots(dataset) => {
                let dataset_str = String::from_utf8_lossy(&dataset).to_string();
                if let Err(msg) = self.validate_zfs_dataset(&dataset_str) {
                    return Response::error(msg);
                }
                handle_zfs_list_snapshots(dataset_str).await
            }
            Request::CloneZfs(_)
            | Request::SnapshotZfs(_)
            | Request::DeleteZfs(_)
            | Request::SetMountpointZfs(_)
            | Request::UnmountZfs(_) => Response::error(
                "legacy unowned ZFS mutation request is disabled; use an owned ZFS request"
                    .to_string(),
            ),
            Request::SnapshotZfsOwned((source, snapshot, identity)) => {
                let source_str = match decode_zfs_wire_target(source, "owned ZFS source") {
                    Ok(source) => source,
                    Err(message) => return Response::error(message),
                };
                let snapshot_str = match decode_zfs_wire_target(snapshot, "owned ZFS snapshot") {
                    Ok(snapshot) => snapshot,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&source_str) {
                    return Response::error(msg);
                }
                if let Err(msg) = self.validate_zfs_dataset(&snapshot_str) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_snapshot_owned(source_str, snapshot_str, identity, peer_cred).await
            }
            Request::CreateZfsOwned((dataset, identity)) => {
                let dataset_str = match decode_zfs_wire_target(dataset, "owned ZFS dataset") {
                    Ok(dataset) => dataset,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_child_dataset(&dataset_str) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_create_owned(dataset_str, identity, peer_cred).await
            }
            Request::CloneZfsOwned((snapshot, clone, identity)) => {
                let snapshot_str = match decode_zfs_wire_target(snapshot, "owned ZFS snapshot") {
                    Ok(snapshot) => snapshot,
                    Err(message) => return Response::error(message),
                };
                let clone_str = match decode_zfs_wire_target(clone, "owned ZFS clone") {
                    Ok(clone) => clone,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&snapshot_str) {
                    return Response::error(msg);
                }
                if let Err(msg) = self.validate_zfs_dataset(&clone_str) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_clone_owned(snapshot_str, clone_str, identity, peer_cred).await
            }
            Request::DeleteZfsOwned((target, policy)) => {
                let target_str = match decode_zfs_wire_target(target, "owned ZFS delete target") {
                    Ok(target) => target,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&target_str) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_delete_owned(target_str, policy, peer_cred).await
            }
            Request::UnmountZfsOwned((dataset, policy)) => {
                let dataset_str = match decode_zfs_wire_target(dataset, "owned ZFS unmount target")
                {
                    Ok(dataset) => dataset,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&dataset_str) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_unmount_owned(dataset_str, policy, peer_cred).await
            }
            Request::RenewZfsLease(request) => {
                for target in &request.targets {
                    let target = match std::str::from_utf8(target) {
                        Ok(target) => target,
                        Err(_) => {
                            return Response::error("invalid UTF-8 ZFS lease target".to_string());
                        }
                    };
                    if let Err(msg) = self.validate_zfs_dataset(target) {
                        return Response::error(msg);
                    }
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_renew_lease(request, peer_cred).await
            }
            Request::DeleteZfsExact((target, policy)) => {
                let target = match String::from_utf8(target) {
                    Ok(target) => target,
                    Err(_) => {
                        return Response::error(
                            "invalid UTF-8 exact ZFS delete target".to_string(),
                        );
                    }
                };
                if let Err(msg) = self.validate_zfs_dataset(&target) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_delete_exact(target, policy, peer_cred).await
            }
            Request::UnmountZfsExact((target, policy)) => {
                let target = match String::from_utf8(target) {
                    Ok(target) => target,
                    Err(_) => {
                        return Response::error(
                            "invalid UTF-8 exact ZFS unmount target".to_string(),
                        );
                    }
                };
                if let Err(msg) = self.validate_zfs_dataset(&target) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_unmount_exact(target, policy, peer_cred).await
            }
            Request::PrepareZfsCloneTeardownExact((target, policy)) => {
                let target = match decode_zfs_wire_target(target, "exact ZFS teardown target") {
                    Ok(target) => target,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&target) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                crate::operations::handle_zfs_prepare_clone_teardown_exact(
                    target, policy, peer_cred,
                )
                .await
            }
            Request::ConfirmZfsAbsentExact((target, policy)) => {
                let target = match decode_zfs_wire_target(target, "exact ZFS absence target") {
                    Ok(target) => target,
                    Err(message) => return Response::error(message),
                };
                if let Err(msg) = self.validate_zfs_dataset(&target) {
                    return Response::error(msg);
                }
                let _guard = self.zfs_mutations.lock().await;
                handle_zfs_confirm_absent_exact(target, policy).await
            }
            Request::CloneBtrfs((source, destination)) => {
                let source_str = String::from_utf8_lossy(&source).to_string();
                let destination_str = String::from_utf8_lossy(&destination).to_string();
                let source_path = match self.validate_btrfs_path(&source_str) {
                    Ok(path) => path,
                    Err(msg) => return Response::error(msg),
                };
                let destination_path = match self.validate_btrfs_path(&destination_str) {
                    Ok(path) => path,
                    Err(msg) => return Response::error(msg),
                };
                handle_btrfs_clone(
                    source_path.to_string_lossy().into_owned(),
                    destination_path.to_string_lossy().into_owned(),
                    peer_cred,
                )
                .await
            }
            Request::SnapshotBtrfs((source, destination)) => {
                let source_str = String::from_utf8_lossy(&source).to_string();
                let destination_str = String::from_utf8_lossy(&destination).to_string();
                let source_path = match self.validate_btrfs_path(&source_str) {
                    Ok(path) => path,
                    Err(msg) => return Response::error(msg),
                };
                let destination_path = match self.validate_btrfs_path(&destination_str) {
                    Ok(path) => path,
                    Err(msg) => return Response::error(msg),
                };
                handle_btrfs_snapshot(
                    source_path.to_string_lossy().into_owned(),
                    destination_path.to_string_lossy().into_owned(),
                    peer_cred,
                )
                .await
            }
            Request::DeleteBtrfs(target) => {
                let target_str = String::from_utf8_lossy(&target).to_string();
                let target_path = match self.validate_btrfs_path(&target_str) {
                    Ok(path) => path,
                    Err(msg) => return Response::error(msg),
                };
                // SECURITY: only the subvolume's owner (or root) may delete
                // it (SEC-351).
                handle_btrfs_delete(target_path.to_string_lossy().into_owned(), peer_cred).await
            }
            Request::QgroupShowBtrfs(path) => {
                let path_str = String::from_utf8_lossy(&path).to_string();
                if let Err(msg) = self.validate_btrfs_path(&path_str) {
                    return Response::error(msg);
                }
                handle_btrfs_qgroup_show(path_str).await
            }
            Request::ZfsListSnapshot(snapshot_id) => {
                // Snapshot id is `<dataset>@<label>`; validate the
                // dataset prefix against the allowed list so we don't
                // leak host-side snapshot bytes through the daemon.
                let snapshot_str = String::from_utf8_lossy(&snapshot_id).to_string();
                let dataset = snapshot_str.split('@').next().unwrap_or("");
                if let Err(msg) = self.validate_zfs_dataset(dataset) {
                    return Response::error(msg);
                }
                handle_zfs_list_snapshot(snapshot_str).await
            }
            Request::MountAgentHarborFsFuse(req) => {
                // SECURITY: the FUSE host runs as, and its runtime state is
                // chowned to, the requested identity; a root-run host over a
                // caller-chosen lower layer is a privilege escalation.
                if let Some(refusal) = refuse_unauthorized_identity(
                    "MountAgentHarborFsFuse",
                    req.uid,
                    req.gid,
                    peer_cred,
                ) {
                    return refusal;
                }
                // SECURITY: the mount point must lie under the caller's
                // per-user root; `mount_point: /etc` made the daemon chown
                // /etc to the caller (`containment`).
                let mount_point = match self.contain_fuse_mount_point(&req, peer_cred) {
                    Ok(mount_point) => mount_point,
                    Err(refusal) => return *refusal,
                };
                self.handle_mount_agentharborfs_fuse(req, mount_point, &session_id).await
            }
            Request::UnmountAgentHarborFsFuse(mount_point) => {
                self.handle_unmount_agentharborfs_fuse(&mount_point).await
            }
            Request::StatusAgentHarborFsFuse(mount_point) => {
                self.handle_status_agentharborfs_fuse(&mount_point).await
            }
            Request::MountAgentHarborFsInterpose(req) => {
                // SECURITY: the interpose daemon runs as, and its runtime
                // directory is chowned to, the requested identity.
                if let Some(refusal) = refuse_unauthorized_identity(
                    "MountAgentHarborFsInterpose",
                    req.uid,
                    req.gid,
                    peer_cred,
                ) {
                    return refusal;
                }
                let user_root = match self.contain_interpose_paths(
                    "MountAgentHarborFsInterpose",
                    &req,
                    None,
                    peer_cred,
                ) {
                    Ok(user_root) => user_root,
                    Err(refusal) => return *refusal,
                };
                self.do_mount_agentharborfs_interpose(
                    req,
                    None,
                    user_root,
                    self.log_level().to_string(),
                    self.log_to_file(),
                    self.log_dir(),
                    session_id.clone(),
                )
                .await
            }
            Request::MountAgentHarborFsInterposeWithHints((req, hints)) => {
                if let Some(refusal) = refuse_unauthorized_identity(
                    "MountAgentHarborFsInterposeWithHints",
                    req.uid,
                    req.gid,
                    peer_cred,
                ) {
                    return refusal;
                }
                // SECURITY: the runtime directory and socket must lie under
                // the caller's per-user root; `socket_path: /etc/shadow`
                // unlinked /etc/shadow and chowned /etc (`containment`).
                let user_root = match self.contain_interpose_paths(
                    "MountAgentHarborFsInterposeWithHints",
                    &req,
                    Some(&hints),
                    peer_cred,
                ) {
                    Ok(user_root) => user_root,
                    Err(refusal) => return *refusal,
                };
                self.do_mount_agentharborfs_interpose(
                    req,
                    Some(hints),
                    user_root,
                    self.log_level().to_string(),
                    self.log_to_file(),
                    self.log_dir(),
                    session_id.clone(),
                )
                .await
            }
            Request::UnmountAgentHarborFsInterpose(socket) => {
                self.handle_unmount_agentharborfs_interpose(&socket).await
            }
            Request::StatusAgentHarborFsInterpose(socket) => {
                self.handle_status_agentharborfs_interpose(&socket).await
            }
            Request::ResolveUserRoot(req) => {
                // SECURITY: a peer learns, and has the daemon make, only the
                // per-user root of an identity it holds, as for a mount
                // request. A peer without credentials is refused outright:
                // it could otherwise make roots for the daemon's own uid.
                if peer_cred.is_none() {
                    warn!(
                        operation = "requested_identity_denied",
                        request = "ResolveUserRoot",
                        requested_uid = req.uid,
                        "Rejected a per-user root request from a peer without credentials"
                    );
                    return Response::error(
                        "ResolveUserRoot refused: peer credentials unavailable".to_string(),
                    );
                }
                if let Some(refusal) =
                    refuse_unauthorized_identity("ResolveUserRoot", req.uid, req.gid, peer_cred)
                {
                    return refusal;
                }
                self.handle_resolve_user_root(req.uid, req.gid)
            }
            Request::LaunchAgentHarborFsSandbox(req) => {
                // SECURITY: the trampoline accepts arbitrary argv/uid/gid
                // and exec's them. When the daemon is running as root
                // (e.g. the macOS LaunchDaemon installed under root),
                // any uid in the request becomes the effective uid of
                // the child via `setuid(uid)` in pre_exec. Reject any
                // request that asks to run as a uid other than the
                // peer's own (root peers may impersonate, mirroring how
                // root would do so directly).
                if let Some(refusal) = refuse_unauthorized_identity(
                    "LaunchAgentHarborFsSandbox",
                    req.uid,
                    req.gid,
                    peer_cred,
                ) {
                    return refusal;
                }
                #[cfg(target_os = "macos")]
                {
                    self.handle_launch_agentharborfs_sandbox(req, fds, active_sessions).await
                }
                #[cfg(not(target_os = "macos"))]
                {
                    // Silence unused variable warnings on non-macOS platforms
                    let _ = (req, fds, active_sessions);
                    Response::error("macOS launcher not available on this platform".to_string())
                }
            }
            Request::RegisterDecisionToken(reg) => {
                // SECURITY: only a peer that is the daemon's own euid (the
                // broker runs in-process as the same user the daemon serves) or
                // a root peer may register elevation capabilities
                // (`elevation::authorize_elevation_peer`). Any other peer, a
                // sandboxed agent holding the socket among them, would
                // otherwise arm an unsandboxed run of its own command.
                if let Err(msg) =
                    crate::elevation::authorize_elevation_peer("RegisterDecisionToken", peer_cred)
                {
                    warn!(
                        operation = "register_decision_token_denied",
                        peer_uid = ?peer_cred.map(|c| c.uid),
                        reason = %msg,
                        "Rejected RegisterDecisionToken from a peer that may not arm an elevation"
                    );
                    return Response::error(msg);
                }
                if let Some(refusal) = refuse_unauthorized_identity(
                    "RegisterDecisionToken",
                    reg.run_as_uid,
                    reg.run_as_gid,
                    peer_cred,
                ) {
                    return refusal;
                }
                self.decision_tokens.register(
                    reg.decision_token,
                    ElevationCapability {
                        canonical_command: reg.canonical_command,
                        run_as_uid: reg.run_as_uid,
                        run_as_gid: reg.run_as_gid,
                        // `peer_cred` is `Some` here: the check above refuses
                        // an unverified peer.
                        registered_by_uid: peer_cred.map_or(u32::MAX, |c| c.uid),
                    },
                );
                Response::success()
            }
            Request::RunElevated(req) => {
                // SECURITY: only root or the daemon's own user may redeem an
                // elevation, so a token that leaks into a sandbox is useless
                // there (`elevation::authorize_elevation_peer`).
                if let Err(msg) =
                    crate::elevation::authorize_elevation_peer("RunElevated", peer_cred)
                {
                    warn!(
                        operation = "run_elevated_denied",
                        requested_uid = req.run_as_uid,
                        peer_uid = ?peer_cred.map(|c| c.uid),
                        reason = %msg,
                        "Rejected RunElevated from a peer that may not run an elevation"
                    );
                    return Response::error(msg);
                }
                // Authorize by the broker-minted single-use decision_token, not
                // the raw peer uid: the broker owns sudo policy. The token must
                // already be registered (RegisterDecisionToken) and bound to
                // the exact command + identity; validation consumes it.
                //
                // SECURITY: derive the canonical command from the argv the
                // daemon is about to execute. The request's `canonical_command`
                // is a caller-supplied label, so using it as the authorization
                // subject would let a bearer of a valid token keep the approved
                // label while swapping `argv` to a different executable.
                let actual_canonical = match canonical_command_from_argv_bytes(&req.argv) {
                    Ok(canonical) => canonical,
                    Err(msg) => {
                        warn!(
                            operation = "run_elevated_denied",
                            requested_uid = req.run_as_uid,
                            reason = %msg,
                            "Rejected RunElevated: argv canonicalization failed"
                        );
                        return Response::error(msg);
                    }
                };
                if req.canonical_command != actual_canonical {
                    let msg =
                        "RunElevated refused: canonical_command does not match argv".to_string();
                    warn!(
                        operation = "run_elevated_denied",
                        requested_uid = req.run_as_uid,
                        reason = %msg,
                        "Rejected RunElevated: caller-supplied canonical command diverged from argv"
                    );
                    return Response::error(msg);
                }
                // Check the working directory before the single-use token is
                // spent, so a refused workdir does not burn an approved token
                // (the handler opens it again the same way).
                if let Err(msg) = crate::elevation::open_elevated_cwd(&req.workdir) {
                    warn!(
                        operation = "run_elevated_denied",
                        requested_uid = req.run_as_uid,
                        reason = %msg,
                        "Rejected RunElevated: working directory not usable"
                    );
                    return Response::error(msg);
                }
                if let Err(msg) = self.decision_tokens.validate_and_consume(
                    &req.decision_token,
                    &actual_canonical,
                    req.run_as_uid,
                    req.run_as_gid,
                ) {
                    warn!(
                        operation = "run_elevated_denied",
                        requested_uid = req.run_as_uid,
                        reason = %msg,
                        "Rejected RunElevated: decision_token validation failed"
                    );
                    return Response::error(msg);
                }
                // Defense in depth: the daemon must also be able to *reach* the
                // requested identity. A non-root daemon can only run as its own
                // euid; a root daemon may run as anyone. This mirrors
                // `authorize_requested_identity`'s unverified-peer branch and keeps
                // the unprivileged test path (target == daemon euid) working.
                if let Err(msg) = authorize_elevated_identity(req.run_as_uid) {
                    warn!(
                        operation = "run_elevated_denied_identity",
                        requested_uid = req.run_as_uid,
                        reason = %msg,
                        "Rejected RunElevated: daemon cannot assume requested identity"
                    );
                    return Response::error(msg);
                }
                self.handle_run_elevated(req, fds, active_sessions).await
            }
            Request::ResetFskit(req) => {
                // Reboot-free fskitd reset (Task-Resource-Management M0). The
                // daemon runs as root, so it performs killall/registry-edit
                // directly. The handler itself gates on confirmed
                // exhaustion/phantoms (unless `force`) and refuses over a live
                // AgentHarborFS mount.
                handle_reset_fskit(req.force).await
            }
            Request::RecoverAgentHarborFsWedge(_) => {
                // Aggressive recovery for a WEDGED FSKit stack (deadlocked
                // extension + unkillable mounts) — the case ResetFskit refuses.
                // killall AgentHarborFSKitExtension, force-unmount live mounts, reset
                // fskitd. Root-only, so it lives here to keep dev recovery
                // sudo-free.
                handle_recover_agentharborfs_wedge().await
            }
            Request::ValidateZfsDataset(dataset) => {
                let dataset_str = String::from_utf8_lossy(&dataset).to_string();
                match self.validate_zfs_dataset(&dataset_str) {
                    Ok(()) => Response::success(),
                    Err(msg) => Response::error(msg),
                }
            }
            Request::ValidateZfsOwnedProtocol(dataset) => {
                let dataset_str = String::from_utf8_lossy(&dataset).to_string();
                match self.validate_zfs_dataset(&dataset_str) {
                    Ok(()) => Response::success(),
                    Err(msg) => Response::error(msg),
                }
            }
            Request::ValidateZfsOwnedCreateProtocol(dataset) => {
                let dataset_str = String::from_utf8_lossy(&dataset).to_string();
                match self.validate_zfs_dataset(&dataset_str) {
                    Ok(()) => Response::success(),
                    Err(msg) => Response::error(msg),
                }
            }
        }
    }

    async fn handle_mount_agentharborfs_fuse(
        &self,
        request: AgentHarborFsFuseMountRequest,
        mount_point: crate::containment::ContainedPath,
        session_id: &str,
    ) -> Response {
        handle_mount_agentharborfs_fuse(self.fuse_manager(), request, mount_point, session_id).await
    }

    /// The per-user root of `uid` (`<base>/<uid>`, made when missing).
    fn user_root(
        &self,
        uid: u32,
        gid: u32,
    ) -> Result<crate::containment::UserRoot, crate::containment::ContainError> {
        crate::containment::UserRoot::open(&self.user_root_base, uid, gid)
    }

    /// Answer `ResolveUserRoot` for an identity already authorised: make the
    /// per-user root of `uid` when missing (daemon-owned, 0755) and name it,
    /// so the client places its mount points and interpose sockets where
    /// the containment of its later requests accepts them.
    fn handle_resolve_user_root(&self, uid: u32, gid: u32) -> Response {
        match self.user_root(uid, gid) {
            Ok(root) => {
                debug!(
                    operation = "resolve_user_root",
                    uid,
                    user_root = %root.path().display(),
                    "Resolved the per-user root"
                );
                Response::success_with_path(root.path().to_string_lossy().into_owned())
            }
            Err(error) => {
                warn!(
                    operation = "resolve_user_root",
                    uid,
                    error = %error,
                    "Could not open the per-user root"
                );
                Response::error(format!("ResolveUserRoot failed: {error}"))
            }
        }
    }

    /// Contain the FUSE mount point `req` names under the caller's per-user
    /// root and check what exists of it, or answer the refusal. Nothing is
    /// created, chowned or chmodded outside the root.
    fn contain_fuse_mount_point(
        &self,
        req: &AgentHarborFsFuseMountRequest,
        peer_cred: Option<PeerCred>,
    ) -> Result<crate::containment::ContainedPath, Box<Response>> {
        const REQUEST: &str = "MountAgentHarborFsFuse";
        let contained = self.user_root(req.uid, req.gid).and_then(|root| {
            let path = root.contain_bytes("FUSE mount point", &req.mount_point)?;
            path.check()?;
            Ok(path)
        });
        contained.map_err(|error| refuse_uncontained_path(REQUEST, req.uid, peer_cred, &error))
    }

    /// Contain the runtime directory and socket of an interpose mount (the
    /// hints, or their defaults) under the caller's per-user root, or answer
    /// the refusal. Nothing is created, chowned or unlinked outside the root.
    pub(crate) fn contain_interpose_paths(
        &self,
        request_name: &str,
        req: &AgentHarborFsInterposeMountRequest,
        hints: Option<&AgentHarborFsInterposeMountHints>,
        peer_cred: Option<PeerCred>,
    ) -> Result<crate::containment::UserRoot, Box<Response>> {
        let user_root = self
            .user_root(req.uid, req.gid)
            .map_err(|error| refuse_uncontained_path(request_name, req.uid, peer_cred, &error))?;
        crate::interpose_manager::check_hint_containment(&user_root, hints)
            .map_err(|error| refuse_uncontained_path(request_name, req.uid, peer_cred, &error))?;
        Ok(user_root)
    }

    async fn handle_unmount_agentharborfs_fuse(&self, mount_point: &[u8]) -> Response {
        handle_unmount_agentharborfs_fuse(self.fuse_manager(), mount_point).await
    }

    async fn handle_status_agentharborfs_fuse(&self, mount_point: &[u8]) -> Response {
        handle_status_agentharborfs_fuse(self.fuse_manager(), mount_point).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn do_mount_agentharborfs_interpose(
        &self,
        request: AgentHarborFsInterposeMountRequest,
        hints: Option<AgentHarborFsInterposeMountHints>,
        user_root: crate::containment::UserRoot,
        log_level: String,
        log_to_file: bool,
        log_dir: &std::path::Path,
        session_id: String,
    ) -> Response {
        let manager = self.interpose_manager();
        match manager
            .mount(
                request,
                hints,
                user_root,
                &log_level,
                log_to_file,
                log_dir,
                &session_id,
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

    async fn handle_unmount_agentharborfs_interpose(&self, socket: &[u8]) -> Response {
        handle_unmount_agentharborfs_interpose(self.interpose_manager(), socket).await
    }

    async fn handle_status_agentharborfs_interpose(&self, socket: &[u8]) -> Response {
        handle_status_agentharborfs_interpose(self.interpose_manager(), socket).await
    }

    #[cfg(target_os = "macos")]
    async fn handle_launch_agentharborfs_sandbox(
        &self,
        request: crate::types::MacosLaunchRequest,
        recv_fds: ReceivedFdGuard,
        active_sessions: ActiveSessions,
    ) -> Response {
        use std::ffi::CString;
        use std::fs::{OpenOptions, create_dir_all};
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        // Capture session start time for telemetry
        let session_start = std::time::Instant::now();

        fn logs_base_dir() -> std::path::PathBuf {
            if let Ok(sudo_user) = std::env::var("SUDO_USER") {
                return std::path::PathBuf::from(format!(
                    "/Users/{}/Library/Logs/agent-harbor",
                    sudo_user
                ));
            }
            if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
                return home.join("Library/Logs/agent-harbor");
            }
            std::path::PathBuf::from("/tmp/agent-harbor-logs")
        }

        fn append_log(path: &std::path::Path, msg: &str) {
            if let Some(parent) = path.parent() {
                let _ = create_dir_all(parent);
            }
            match OpenOptions::new().create(true).append(true).mode(0o644).open(path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", msg);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to append trampoline log");
                }
            }
        }

        let log_file = logs_base_dir().join("agentharborfs-trampoline.log");

        // Read timeout configuration from environment variable (default 300 seconds = 5 minutes)
        let timeout_secs = std::env::var("AH_SANDBOX_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(300);
        let argv: Vec<String> = match request
            .argv
            .into_iter()
            .map(|b| String::from_utf8(b).map_err(|e| e.to_string()))
            .collect()
        {
            Ok(v) => v,
            Err(err) => return Response::error(format!("invalid argv: {err}")),
        };
        if argv.is_empty() {
            return Response::error("argv is empty".to_string());
        }

        let mut env: Vec<(String, String)> = match request
            .env
            .into_iter()
            .map(|(k, v)| {
                let ks = String::from_utf8(k).map_err(|e| e.to_string())?;
                let vs = String::from_utf8(v).map_err(|e| e.to_string())?;
                Ok((ks, vs))
            })
            .collect::<Result<Vec<_>, String>>()
        {
            Ok(env) => env,
            Err(err) => return Response::error(format!("invalid env: {err}")),
        };
        let mut arg0_override = None;
        env.retain(|(key, value)| {
            if key == RUN_ELEVATED_ARG0_ENV {
                arg0_override = Some(value.clone());
                false
            } else {
                true
            }
        });
        // The agent-sandbox marker (SDS3, `specs/Encrypted-Chat-History-Database.md`
        // § "The sandbox marker"): the workload's environment is exactly
        // `env` (the spawn below clears its own first), and the marker is
        // its last entry, whatever the request carried.
        ah_domain_types::agent_harbor_state::mark_agent_sandbox_env(&mut env);

        let workdir = String::from_utf8(request.workdir).unwrap_or_else(|_| "/".to_string());
        let chroot_path = String::from_utf8(request.chroot).unwrap_or_default();
        let uid = request.uid;
        let gid = request.gid;
        let allow_read: Vec<String> = request
            .allow_read
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let allow_write: Vec<String> = request
            .allow_write
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let allow_exec: Vec<String> = request
            .allow_exec
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let deny_read: Vec<String> = request
            .deny_read
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let allow_unix_sockets: Vec<String> = request
            .allow_unix_sockets
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let mmap_exec_allowlist: Vec<String> = request
            .mmap_exec_allowlist
            .into_iter()
            .filter_map(|b| String::from_utf8(b).ok())
            .collect();
        let mmap_exec_policy = request.mmap_exec_policy;
        let allow_network = request.allow_network;
        let allow_file_map = request.allow_file_map;
        let harden_process = request.harden_process;
        let apply_seatbelt = request.apply_seatbelt;
        let stdio_mode = request.stdio_mode;
        let fd_count = request.fd_count;
        let session_socket = request.session_socket.clone();
        let apply_chroot = request.apply_chroot;
        let use_pty = stdio_mode == 2 && !session_socket.is_empty();
        let authorized_chroot_path = if apply_chroot && !chroot_path.is_empty() {
            match authorize_chroot_cleanup_path(Path::new(&chroot_path)) {
                Ok(path) => Some(path),
                Err(err) => {
                    warn!(
                        operation = "launch_agentharborfs_sandbox_chroot_denied",
                        chroot_path = %chroot_path,
                        reason = %err,
                        "Rejected sandbox launch request: unsafe chroot path"
                    );
                    return Response::error(format!("invalid chroot path: {err}"));
                }
            }
        } else {
            None
        };
        let chroot_path = authorized_chroot_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or(chroot_path);

        let path_env = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();

        // Telemetry: Log launch request details with timestamp
        let session_socket_str =
            String::from_utf8(request.session_socket.clone()).unwrap_or_default();
        append_log(
            &log_file,
            &format!(
                "[{}] launch request: argv={:?} chroot={} workdir={} uid={} gid={} env_keys_count={} path={} stdio_mode={} fd_count={} session_socket={} timeout_secs={}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                argv,
                chroot_path,
                workdir,
                uid,
                gid,
                env.len(),
                path_env,
                stdio_mode,
                fd_count,
                session_socket_str,
                timeout_secs
            ),
        );

        // Telemetry: Log Seatbelt configuration summary
        if apply_seatbelt {
            append_log(
                &log_file,
                &format!(
                    "[{}] Seatbelt config: allow_read={} paths, allow_write={} paths, allow_exec={} paths, deny_read={} paths, allow_unix_sockets={} paths, allow_network={}, allow_file_map={}, mmap_exec_policy={}, harden_process={}",
                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                    allow_read.len(),
                    allow_write.len(),
                    allow_exec.len(),
                    deny_read.len(),
                    allow_unix_sockets.len(),
                    allow_network,
                    allow_file_map,
                    mmap_exec_policy,
                    harden_process
                ),
            );
        }

        let mut cmd = daemon_command(&argv[0]);
        // tokio::process::Command exposes arg0 as an inherent method (no CommandExt
        // import needed); mirrors the handle_run_elevated path below.
        #[cfg(unix)]
        if let Some(arg0) = arg0_override.as_deref() {
            cmd.arg0(arg0);
        }
        if argv.len() > 1 {
            cmd.args(&argv[1..]);
        }
        // Default stdio: inherit (keeps TTY); when session socket is provided, use piped stdio for relay unless FDs were provided.
        let mut pty_master_fd: Option<libc::c_int> = None;
        let mut pty_reader: Option<tokio::io::ReadHalf<tokio::fs::File>> = None;
        let mut pty_writer: Option<tokio::io::WriteHalf<tokio::fs::File>> = None;

        if stdio_mode == 1 && fd_count >= 3 && recv_fds.as_slice().len() >= 3 {
            // Duplicate caller-provided stdio descriptors before transferring
            // ownership to Command. The SCM_RIGHTS originals stay guarded and
            // are closed on every return or cancellation path.
            let stdio_fds = match duplicate_fds_for_child(recv_fds.as_slice(), 3) {
                Ok(fds) => fds,
                Err(error) => {
                    return Response::error(format!(
                        "failed to duplicate sandbox stdio fds: {error}"
                    ));
                }
            };
            // SAFETY: all three descriptors are fresh dup results owned by
            // this scope; Stdio takes ownership of them.
            unsafe {
                cmd.stdin(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[0],
                )));
                cmd.stdout(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[1],
                )));
                cmd.stderr(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[2],
                )));
            }
        } else if stdio_mode == 3 && fd_count >= 1 && !recv_fds.as_slice().is_empty() {
            // stdio_mode == 3: Receive PTY slave FD via SCM_RIGHTS from CLI.
            // The CLI creates the PTY pair and sends the slave FD to us.
            // We use this slave as stdin/stdout/stderr for the sandboxed process.
            // This mode is preferred because it keeps the PTY master on the CLI side,
            // giving the user direct terminal control.
            let slave_fd = match duplicate_fd_for_child(recv_fds.as_slice()[0]) {
                Ok(fd) => fd,
                Err(error) => {
                    return Response::error(format!(
                        "failed to duplicate sandbox PTY slave fd: {error}"
                    ));
                }
            };
            append_log(
                &log_file,
                &format!(
                    "received PTY slave fd={} via SCM_RIGHTS (stdio_mode=3)",
                    slave_fd
                ),
            );
            let [slave_stdin, slave_stdout, slave_stderr] =
                match pty_slave_stdio_for_child(slave_fd) {
                    Ok(stdio) => stdio,
                    Err(err) => {
                        return Response::error(format!(
                            "failed to duplicate sandbox PTY stdio fd: {err}"
                        ));
                    }
                };
            cmd.stdin(std::process::Stdio::from(slave_stdin))
                .stdout(std::process::Stdio::from(slave_stdout))
                .stderr(std::process::Stdio::from(slave_stderr));
            // No PTY master relay needed here - CLI owns the master and handles the relay
        } else if use_pty {
            // stdio_mode == 2: Daemon creates PTY pair locally.
            // This is the fallback when the CLI cannot send FDs via SCM_RIGHTS.
            match nix::pty::openpty(None, None) {
                Ok(pty) => {
                    // SECURITY (SEC-720): see `mark_pty_cloexec`.
                    if let Err(err) = mark_pty_cloexec(&pty) {
                        return Response::error(format!("failed to set up sandbox PTY: {err}"));
                    }
                    let master_file: std::fs::File = pty.master.into();
                    let master_fd_raw = master_file.as_raw_fd();
                    pty_master_fd = Some(master_fd_raw);
                    let master_async = tokio::fs::File::from_std(master_file);
                    let (r, w) = tokio::io::split(master_async);
                    pty_reader = Some(r);
                    pty_writer = Some(w);

                    let slave_file: std::fs::File = pty.slave.into();
                    // `File::try_clone` duplicates with F_DUPFD_CLOEXEC.
                    let (slave_stdout, slave_stderr) =
                        match (slave_file.try_clone(), slave_file.try_clone()) {
                            (Ok(stdout), Ok(stderr)) => (stdout, stderr),
                            (Err(err), _) | (_, Err(err)) => {
                                return Response::error(format!(
                                    "failed to duplicate sandbox PTY stdio fd: {err}"
                                ));
                            }
                        };

                    cmd.stdin(std::process::Stdio::from(slave_file))
                        .stdout(std::process::Stdio::from(slave_stdout))
                        .stderr(std::process::Stdio::from(slave_stderr));
                }
                Err(err) => {
                    append_log(
                        &log_file,
                        &format!(
                            "failed to allocate PTY: {}; falling back to piped stdio",
                            err
                        ),
                    );
                    cmd.stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped());
                }
            }
        } else if session_socket.is_empty() {
            cmd.stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::inherit());
        } else {
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
        }
        cmd.env_clear();

        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.current_dir(&workdir);

        let allow_read_cloned = allow_read.clone();
        let allow_write_cloned = allow_write.clone();
        let allow_exec_cloned = allow_exec.clone();
        let deny_read_cloned = deny_read.clone();
        let allow_unix_sockets_cloned = allow_unix_sockets.clone();
        let mmap_exec_allowlist_cloned = mmap_exec_allowlist.clone();
        let _workdir_for_log = workdir.clone();

        // Helper to write pre_exec errors to log file (can be used inside forked child)
        // This is needed because Rust's spawn error communication only passes the errno,
        // not custom error messages from pre_exec closures.
        fn preexec_log(log_path: &std::path::Path, msg: &str) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path)
            {
                let _ = writeln!(f, "pre_exec error: {}", msg);
                let _ = f.sync_all(); // Force flush to disk
            }
        }

        // Write to stderr using raw syscall - works even after chroot() since fd 2 is already open.
        // This is crucial because after chroot(), file-based logging fails (paths don't exist).
        fn preexec_stderr(msg: &str) {
            let full_msg = format!("PREEXEC: {}\n", msg);
            let bytes = full_msg.as_bytes();
            unsafe {
                libc::write(2, bytes.as_ptr() as *const libc::c_void, bytes.len());
            }
        }
        let log_file_for_preexec = log_file.clone();

        // SECURITY (SEC-720): `daemon_command` registered the hook that
        // marks every descriptor above 2 close-on-exec as `cmd`'s first
        // hook, so it runs before the chroot/setuid/seatbelt hook below,
        // while the child is still unconfined; std runs every hook after
        // its `dup2` of the stdio, so the stdio is untouched. The workload
        // is handed nothing above 2 on purpose.

        if apply_chroot && !chroot_path.is_empty() {
            let chroot_c = match CString::new(chroot_path.clone()) {
                Ok(c) => c,
                Err(_) => return Response::error("invalid chroot path".to_string()),
            };
            let workdir_c =
                CString::new(workdir.clone()).unwrap_or_else(|_| CString::new("/").unwrap());
            let workdir_for_preexec = workdir.clone();
            let log_for_chroot = log_file_for_preexec.clone();
            let chroot_path_for_log = chroot_path.clone();
            unsafe {
                cmd.pre_exec(move || {
                    // Log ACTUAL current uid/euid to verify child is running as root
                    let current_uid = libc::getuid();
                    let current_euid = libc::geteuid();
                    let current_gid = libc::getgid();
                    let current_egid = libc::getegid();
                    preexec_log(&log_for_chroot, &format!(
                        "pre_exec starting: current_uid={} current_euid={} current_gid={} current_egid={} target_uid={} target_gid={} chroot={:?}",
                        current_uid, current_euid, current_gid, current_egid, uid, gid, chroot_path_for_log
                    ));
                    // Use stderr for logging - works even after chroot since fd 2 is already open
                    preexec_stderr(&format!(
                        "pre_exec: uid={} euid={} gid={} egid={} target_uid={} target_gid={}",
                        current_uid, current_euid, current_gid, current_egid, uid, gid
                    ));

                    // Log exact CString path being passed to chroot
                    preexec_log(&log_for_chroot, &format!(
                        "attempting chroot() with path: {:?} (len={})",
                        chroot_c, chroot_c.as_bytes().len()
                    ));
                    preexec_stderr(&format!("attempting chroot({:?})", chroot_c));
                    let chroot_ret = libc::chroot(chroot_c.as_ptr());
                    // Log return value immediately - use stderr since it works across chroot
                    preexec_stderr(&format!("chroot ret={}", chroot_ret));
                    preexec_log(&log_for_chroot, &format!("chroot ret={}", chroot_ret));
                    if chroot_ret != 0 {
                        let err = std::io::Error::last_os_error();
                        preexec_stderr(&format!("chroot FAILED: {:?}", err));
                        preexec_log(&log_for_chroot, &format!("chroot failed: {}", err));
                        return Err(err);
                    }
                    preexec_stderr("chroot succeeded");
                    preexec_log(&log_for_chroot, "chroot succeeded");
                    // If the provided workdir is relative, interpret it from inside the
                    // chroot; if it is absolute, leave as-is. Skip chdir when empty to keep
                    // chroot default.
                    if !workdir_for_preexec.is_empty() {
                        preexec_stderr(&format!("attempting chdir({:?})", workdir_c));
                        if libc::chdir(workdir_c.as_ptr()) != 0 {
                            let err = std::io::Error::last_os_error();
                            let msg = format!("chdir({:?}) after chroot failed: {}", workdir_c, err);
                            preexec_stderr(&format!("chdir FAILED: {:?}", err));
                            preexec_log(&log_for_chroot, &msg);
                            return Err(err);
                        }
                        preexec_stderr("chdir succeeded");
                    }
                    preexec_stderr(&format!("attempting setgid({})", gid));
                    if libc::setgid(gid) != 0 {
                        let err = std::io::Error::last_os_error();
                        let msg = format!("setgid({}) failed: {}", gid, err);
                        preexec_stderr(&format!("setgid FAILED: {:?}", err));
                        preexec_log(&log_for_chroot, &msg);
                        return Err(err);
                    }
                    preexec_stderr("setgid succeeded");
                    preexec_stderr(&format!("attempting setuid({})", uid));
                    if libc::setuid(uid) != 0 {
                        let err = std::io::Error::last_os_error();
                        let msg = format!("setuid({}) failed: {}", uid, err);
                        preexec_stderr(&format!("setuid FAILED: {:?}", err));
                        preexec_log(&log_for_chroot, &msg);
                        return Err(err);
                    }
                    preexec_stderr("setuid succeeded");
                    if apply_seatbelt {
                        preexec_stderr("applying seatbelt...");
                        // Apply seatbelt to child
                        let mut builder = SbplBuilder::new();
                        for p in allow_read_cloned.iter() {
                            builder = builder.allow_read_subpath(p.clone());
                        }
                        for p in allow_write_cloned.iter() {
                            builder = builder.allow_write_subpath(p.clone());
                        }
                        for p in allow_exec_cloned.iter() {
                            builder = builder.allow_exec_subpath(p.clone());
                        }
                        // Deny rules must come after allow rules for proper precedence in SBPL
                        for p in deny_read_cloned.iter() {
                            builder = builder.deny_read_subpath(p.clone());
                        }
                        for s in allow_unix_sockets_cloned.iter() {
                            builder = builder.allow_unix_socket(s.clone());
                        }
                        // Only enable full network access if explicitly requested.
                        // Unix socket allowances are handled via targeted network-outbound rules,
                        // not by enabling all network operations.
                        if allow_network {
                            builder = builder.allow_network();
                        }
                        if allow_file_map {
                            builder = builder.allow_file_map();
                        }
                        match mmap_exec_policy {
                            0 => builder = builder.allow_file_map_executable(),
                            1 => {
                                for p in mmap_exec_allowlist_cloned.iter() {
                                    builder = builder.allow_file_map_executable_subpath(p.clone());
                                }
                            }
                            _ => {}
                        }
                        if harden_process {
                            builder = builder.harden_process_info();
                        }
                        builder = builder.allow_process_fork();
                        if let Err(e) = apply_builder(builder) {
                            let msg = format!("seatbelt apply_builder failed: {}", e);
                            preexec_log(&log_for_chroot, &msg);
                            return Err(std::io::Error::other(msg));
                        }
                    }
                    Ok(())
                });
            }
        } else {
            let log_for_no_chroot = log_file_for_preexec.clone();
            unsafe {
                let workdir_clone = workdir.clone();
                cmd.pre_exec(move || {
                    if libc::setgid(gid) != 0 {
                        let err = std::io::Error::last_os_error();
                        let msg = format!("setgid({}) failed (no chroot): {}", gid, err);
                        preexec_log(&log_for_no_chroot, &msg);
                        return Err(err);
                    }
                    if libc::setuid(uid) != 0 {
                        let err = std::io::Error::last_os_error();
                        let msg = format!("setuid({}) failed (no chroot): {}", uid, err);
                        preexec_log(&log_for_no_chroot, &msg);
                        return Err(err);
                    }
                    // Honor workdir even without chroot to keep launch behavior predictable.
                    if !workdir_clone.is_empty() {
                        let wd_c = CString::new(workdir_clone.clone())
                            .unwrap_or_else(|_| CString::new("/").unwrap());
                        if libc::chdir(wd_c.as_ptr()) != 0 {
                            let err = std::io::Error::last_os_error();
                            let msg = format!("chdir({:?}) failed (no chroot): {}", wd_c, err);
                            preexec_log(&log_for_no_chroot, &msg);
                            return Err(err);
                        }
                    }
                    if apply_seatbelt {
                        // Apply seatbelt to child
                        let mut builder = SbplBuilder::new();
                        for p in allow_read.iter() {
                            builder = builder.allow_read_subpath(p.clone());
                        }
                        for p in allow_write.iter() {
                            builder = builder.allow_write_subpath(p.clone());
                        }
                        for p in allow_exec.iter() {
                            builder = builder.allow_exec_subpath(p.clone());
                        }
                        // Deny rules must come after allow rules for proper precedence in SBPL
                        for p in deny_read.iter() {
                            builder = builder.deny_read_subpath(p.clone());
                        }
                        for s in allow_unix_sockets.iter() {
                            builder = builder.allow_unix_socket(s.clone());
                        }
                        // Only enable full network access if explicitly requested.
                        // Unix socket allowances are handled via targeted network-outbound rules,
                        // not by enabling all network operations.
                        if allow_network {
                            builder = builder.allow_network();
                        }
                        if allow_file_map {
                            builder = builder.allow_file_map();
                        }
                        match mmap_exec_policy {
                            0 => builder = builder.allow_file_map_executable(),
                            1 => {
                                for p in mmap_exec_allowlist.iter() {
                                    builder = builder.allow_file_map_executable_subpath(p.clone());
                                }
                            }
                            _ => {}
                        }
                        if harden_process {
                            builder = builder.harden_process_info();
                        }
                        builder = builder.allow_process_fork();
                        if let Err(e) = apply_builder(builder) {
                            let msg = format!("seatbelt apply_builder failed (no chroot): {}", e);
                            preexec_log(&log_for_no_chroot, &msg);
                            return Err(std::io::Error::other(msg));
                        }
                    }
                    Ok(())
                });
            }
        }

        // Spawn so we can capture the PID and kill on timeout
        let spawn_start = std::time::Instant::now();
        match cmd.spawn() {
            Ok(mut child) => {
                let child_pid = child.id().unwrap_or_default();
                let spawn_duration = spawn_start.elapsed();

                // Register session for tracking
                let chroot_for_tracking = authorized_chroot_path.clone();
                active_sessions.register(child_pid, chroot_for_tracking).await;

                // Telemetry: Log spawn/exec timing with timestamp
                append_log(
                    &log_file,
                    &format!(
                        "[{}] spawned child pid={} argv0={} workdir={} chroot={} uid={} gid={} spawn_time={:.3}ms",
                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                        child_pid,
                        argv[0],
                        workdir,
                        chroot_path,
                        uid,
                        gid,
                        spawn_duration.as_secs_f64() * 1000.0
                    ),
                );

                info!(
                    operation = "sandbox_spawn",
                    pid = %child_pid,
                    command = %argv[0],
                    chroot = %chroot_path,
                    uid = %uid,
                    gid = %gid,
                    stdio_mode = %stdio_mode,
                    session_socket = %session_socket_str,
                    spawn_time_ms = %format!("{:.3}", spawn_duration.as_secs_f64() * 1000.0),
                    "Sandboxed child process spawned"
                );

                // Relay stdio over a single session socket if requested.
                if !session_socket.is_empty() {
                    let session_path =
                        String::from_utf8(session_socket.clone()).unwrap_or_default();
                    let stdout = child.stdout.take();
                    let stderr = child.stderr.take();
                    let mut stdin = child.stdin.take();
                    let mut pty_reader = pty_reader;
                    let pty_writer =
                        pty_writer.map(|w| std::sync::Arc::new(tokio::sync::Mutex::new(w)));
                    let pty_master_fd = pty_master_fd;
                    let log_relay = log_file.clone();
                    let active_sessions_relay = active_sessions.clone();

                    tokio::spawn(async move {
                        use ah_core::task_manager_wire::{CommandChunkPayload, TaskManagerMessage};
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        use tokio::net::UnixStream;
                        use tokio::sync::Mutex;

                        // Connect once and multiplex all frames on a single socket.
                        let mut child = child;
                        let stream = match UnixStream::connect(&session_path).await {
                            Ok(s) => s,
                            Err(err) => {
                                append_log(
                                    &log_relay,
                                    &format!("relay connect to {} failed: {}", session_path, err),
                                );
                                warn!(
                                    operation = "relay_socket_connect_failed",
                                    pid = %child_pid,
                                    session_path = %session_path,
                                    error = %err,
                                    "Failed to connect to session socket, killing child process"
                                );
                                let _ = child.start_kill();
                                let _ = child.wait().await;
                                // Unregister session on socket connection failure
                                active_sessions_relay.unregister(child_pid).await;
                                return;
                            }
                        };

                        let (mut reader, writer) = stream.into_split();
                        let writer = std::sync::Arc::new(Mutex::new(writer));
                        let mut output_relay_handles = Vec::new();

                        // Track last I/O activity for timeout detection
                        let last_io_activity =
                            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_secs(),
                            ));

                        // stdout/PTY relay
                        if let Some(mut pr) = pty_reader.take() {
                            let w_clone = writer.clone();
                            let activity_clone = last_io_activity.clone();
                            let pid_for_pty_relay = child_pid;
                            let sessions_for_pty_relay = active_sessions_relay.clone();
                            output_relay_handles.push(tokio::spawn(async move {
                                let mut buf = [0u8; 4096];
                                loop {
                                    match pr.read(&mut buf).await {
                                        Ok(0) => break,
                                        Ok(n) => {
                                            // Update last I/O activity timestamp
                                            activity_clone.store(
                                                std::time::SystemTime::now()
                                                    .duration_since(std::time::UNIX_EPOCH)
                                                    .unwrap()
                                                    .as_secs(),
                                                std::sync::atomic::Ordering::Relaxed,
                                            );
                                            let msg =
                                                TaskManagerMessage::PtyData(buf[..n].to_vec());
                                            let mut guard = w_clone.lock().await;
                                            if (msg.write_to(&mut *guard).await).is_err() {
                                                // Socket write failed - kill child process
                                                warn!(
                                                    operation = "pty_relay_socket_write_failed",
                                                    pid = %pid_for_pty_relay,
                                                    "PTY relay socket write failed, killing child"
                                                );
                                                unsafe {
                                                    let _ = libc::kill(
                                                        pid_for_pty_relay as i32,
                                                        libc::SIGKILL,
                                                    );
                                                }
                                                sessions_for_pty_relay
                                                    .unregister(pid_for_pty_relay)
                                                    .await;
                                                break;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }));
                        } else {
                            if let Some(mut so) = stdout {
                                let w_clone = writer.clone();
                                let activity_clone = last_io_activity.clone();
                                let pid_for_stdout_relay = child_pid;
                                let sessions_for_stdout_relay = active_sessions_relay.clone();
                                output_relay_handles.push(tokio::spawn(async move {
                                    let mut buf = [0u8; 4096];
                                    loop {
                                        match so.read(&mut buf).await {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                // Update last I/O activity timestamp
                                                activity_clone.store(
                                                    std::time::SystemTime::now()
                                                        .duration_since(std::time::UNIX_EPOCH)
                                                        .unwrap()
                                                        .as_secs(),
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let payload = CommandChunkPayload {
                                                    execution_id: Vec::new(),
                                                    stream: 0,
                                                    data: buf[..n].to_vec(),
                                                };
                                                let msg = TaskManagerMessage::CommandChunk(payload);
                                                let mut guard = w_clone.lock().await;
                                                if (msg.write_to(&mut *guard).await).is_err() {
                                                    // Socket write failed - kill child process
                                                    warn!(
                                                        operation = "stdout_relay_socket_write_failed",
                                                        pid = %pid_for_stdout_relay,
                                                        "Stdout relay socket write failed, killing child"
                                                    );
                                                    unsafe {
                                                        let _ = libc::kill(
                                                            pid_for_stdout_relay as i32,
                                                            libc::SIGKILL,
                                                        );
                                                    }
                                                    sessions_for_stdout_relay
                                                        .unregister(pid_for_stdout_relay)
                                                        .await;
                                                    break;
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                }));
                            }

                            // stderr relay
                            if let Some(mut se) = stderr {
                                let w_clone = writer.clone();
                                let activity_clone = last_io_activity.clone();
                                let pid_for_stderr_relay = child_pid;
                                let sessions_for_stderr_relay = active_sessions_relay.clone();
                                output_relay_handles.push(tokio::spawn(async move {
                                    let mut buf = [0u8; 4096];
                                    loop {
                                        match se.read(&mut buf).await {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                // Update last I/O activity timestamp
                                                activity_clone.store(
                                                    std::time::SystemTime::now()
                                                        .duration_since(std::time::UNIX_EPOCH)
                                                        .unwrap()
                                                        .as_secs(),
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let payload = CommandChunkPayload {
                                                    execution_id: Vec::new(),
                                                    stream: 1,
                                                    data: buf[..n].to_vec(),
                                                };
                                                let msg = TaskManagerMessage::CommandChunk(payload);
                                                let mut guard = w_clone.lock().await;
                                                if (msg.write_to(&mut *guard).await).is_err() {
                                                    // Socket write failed - kill child process
                                                    warn!(
                                                        operation = "stderr_relay_socket_write_failed",
                                                        pid = %pid_for_stderr_relay,
                                                        "Stderr relay socket write failed, killing child"
                                                    );
                                                    unsafe {
                                                        let _ = libc::kill(
                                                            pid_for_stderr_relay as i32,
                                                            libc::SIGKILL,
                                                        );
                                                    }
                                                    sessions_for_stderr_relay
                                                        .unregister(pid_for_stderr_relay)
                                                        .await;
                                                    break;
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                }));
                            }
                        }

                        // Control plane reader (InjectInput/Signal/PtyResize).
                        let writer_for_exit = writer.clone();
                        let log_wait = log_relay.clone();
                        let session_start_for_wait = session_start;

                        // Waiter for child exit that sends ExitStatus on the same socket.
                        let exit_waiter = tokio::spawn(async move {
                            let wait_result = child.wait().await;

                            // The stdout/stderr/PTY relay tasks share the same session socket
                            // as ExitStatus. Once the child has exited, its stdio pipes should
                            // reach EOF; wait for the relay tasks to drain those pipes before
                            // publishing the terminal status frame. This preserves protocol
                            // ordering for already-produced output.
                            for relay in output_relay_handles {
                                let _ = relay.await;
                            }

                            // Unregister session after child exit and output drain.
                            active_sessions_relay.unregister(child_pid).await;

                            match wait_result {
                                Ok(status) => {
                                    let code = session_exit_code(status);
                                    let session_duration = session_start_for_wait.elapsed();

                                    // Telemetry: Log exit status and total session duration
                                    append_log(
                                        &log_wait,
                                        &format!(
                                            "[{}] child {} exited with status {} after {:.3}s",
                                            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                                            child_pid,
                                            code,
                                            session_duration.as_secs_f64()
                                        ),
                                    );

                                    info!(
                                        operation = "sandbox_exit",
                                        pid = %child_pid,
                                        exit_code = %code,
                                        session_duration_secs = %format!("{:.3}", session_duration.as_secs_f64()),
                                        "Sandboxed child process exited"
                                    );

                                    let msg = TaskManagerMessage::ExitStatus(code as u32)
                                        .to_length_prefixed_bytes();
                                    let mut guard = writer_for_exit.lock().await;
                                    let _ = guard.write_all(&msg).await;
                                }
                                Err(err) => {
                                    append_log(
                                        &log_wait,
                                        &format!(
                                            "[{}] failed waiting for child {}: {}",
                                            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                                            child_pid,
                                            err
                                        ),
                                    );

                                    error!(
                                        operation = "sandbox_wait_error",
                                        pid = %child_pid,
                                        error = %err,
                                        "Failed waiting for child process"
                                    );
                                }
                            }
                        });
                        tokio::pin!(exit_waiter);

                        // Timeout checker: periodically check for I/O inactivity
                        let activity_for_timeout = last_io_activity.clone();
                        let log_timeout = log_relay.clone();
                        let timeout_checker = tokio::spawn(async move {
                            let mut interval =
                                tokio::time::interval(std::time::Duration::from_secs(1));
                            loop {
                                interval.tick().await;
                                let last_activity =
                                    activity_for_timeout.load(std::sync::atomic::Ordering::Relaxed);
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_secs();
                                let inactive_duration = now.saturating_sub(last_activity);

                                if inactive_duration >= timeout_secs {
                                    // Timeout triggered - kill the child process
                                    append_log(
                                        &log_timeout,
                                        &format!(
                                            "[{}] TIMEOUT: child {} exceeded inactivity timeout ({} seconds), killing process",
                                            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                                            child_pid,
                                            timeout_secs
                                        ),
                                    );

                                    warn!(
                                        operation = "sandbox_timeout",
                                        pid = %child_pid,
                                        timeout_secs = %timeout_secs,
                                        inactive_duration_secs = %inactive_duration,
                                        "Child process exceeded inactivity timeout, sending SIGKILL"
                                    );

                                    unsafe {
                                        let _ = libc::kill(child_pid as i32, libc::SIGKILL);
                                    }
                                    break;
                                }
                            }
                        });
                        tokio::pin!(timeout_checker);

                        loop {
                            tokio::select! {
                                read_res = TaskManagerMessage::read_from(&mut reader) => {
                                    match read_res {
                                        Ok(TaskManagerMessage::InjectInput(bytes)) => {
                                            // Update last I/O activity on input
                                            last_io_activity.store(
                                                std::time::SystemTime::now()
                                                    .duration_since(std::time::UNIX_EPOCH)
                                                    .unwrap()
                                                    .as_secs(),
                                                std::sync::atomic::Ordering::Relaxed,
                                            );

                                            if let Some(writer) = pty_writer.as_ref() {
                                                let mut guard = writer.lock().await;
                                                let _ = guard.write_all(&bytes).await;
                                                let _ = guard.flush().await;
                                            } else if let Some(stdin) = stdin.as_mut() {
                                                let _ = stdin.write_all(&bytes).await;
                                                let _ = stdin.flush().await;
                                            }
                                        }
                                        Ok(TaskManagerMessage::Signal(sig)) => {
                                            // Update last I/O activity on signal
                                            last_io_activity.store(
                                                std::time::SystemTime::now()
                                                    .duration_since(std::time::UNIX_EPOCH)
                                                    .unwrap()
                                                    .as_secs(),
                                                std::sync::atomic::Ordering::Relaxed,
                                            );

                                            unsafe {
                                                let _ = libc::kill(child_pid as i32, sig as i32);
                                            }
                                        },
                                        Ok(TaskManagerMessage::PtyResize((cols, rows))) => {
                                            if let Some(fd) = pty_master_fd {
                                                let winsize = libc::winsize {
                                                    ws_row: rows,
                                                    ws_col: cols,
                                                    ws_xpixel: 0,
                                                    ws_ypixel: 0,
                                                };
                                                unsafe {
                                                    let _ = libc::ioctl(
                                                        fd,
                                                        libc::TIOCSWINSZ,
                                                        &winsize,
                                                    );
                                                }
                                            }
                                        }
                                        Ok(TaskManagerMessage::ExitStatus(_)) => {
                                            // ignore; daemon owns exit reporting
                                        }
                                        Ok(
                                            TaskManagerMessage::PassthroughPing(_)
                                            | TaskManagerMessage::PassthroughPong(_),
                                        ) => {
                                            // Session-socket follower latency probes are
                                            // meaningful only to passthrough recorder clients.
                                        }
                                        Ok(
                                            TaskManagerMessage::SessionEvent(_)
                                            | TaskManagerMessage::PtyData(_)
                                            | TaskManagerMessage::CommandChunk(_)
                                            | TaskManagerMessage::PtyExit(_)
                                            | TaskManagerMessage::SessionFileEvent(_)
                                            | TaskManagerMessage::RegisterSession(_)
                                            | TaskManagerMessage::RegisterRunner(_)
                                            | TaskManagerMessage::SessionEventSeq(_)
                                            | TaskManagerMessage::SendPrompt(_)
                                            | TaskManagerMessage::DeliverQuestionAnswer(_)
                                            | TaskManagerMessage::DeliverManagerQuestionAnswer(_)
                                            | TaskManagerMessage::BacklogFloor(_)
                                            | TaskManagerMessage::RegisterPromptSubscriber(_)
                                            | TaskManagerMessage::SendPromptOperation(_)
                                            | TaskManagerMessage::PromptDeliveryAck(_)
                                            | TaskManagerMessage::PromptSubscriberReady(_)
                                            | TaskManagerMessage::TerminalStatusPublished(_)
                                            | TaskManagerMessage::ProducerDrained(_)
                                            | TaskManagerMessage::RegisterRecorderControl(_)
                                            | TaskManagerMessage::RecorderControlVerdict(_)
                                            | TaskManagerMessage::ScreenBacklogRequest(..)
                                            | TaskManagerMessage::PrepareUpgrade(..)
                                            | TaskManagerMessage::RunnerReplacing(..)
                                            | TaskManagerMessage::UpgradePrepared(..)
                                            | TaskManagerMessage::RunnerReplacingAborted(..)
                                            | TaskManagerMessage::PtyExitSignal(..)
                                            | TaskManagerMessage::SessionControlAckRequest(_)
                                            | TaskManagerMessage::SessionControlAck(_)
                                            | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
                                            | TaskManagerMessage::NativeWatchVerdict(_)
                                            | TaskManagerMessage::NativeFilesChanged(_)
                                            | TaskManagerMessage::EventsAcknowledged(_)
                                            | TaskManagerMessage::InterruptTurn(_)
                                            | TaskManagerMessage::RegisterTurnControl(_)
                                            | TaskManagerMessage::GateDecision(_),
                                        ) => {
                                            // These recorder-originated or ACP-only messages are
                                            // not controls for this child process. BacklogFloor is
                                            // a server->follower frame (Session-Sharing M14),
                                            // likewise not a child-process control.
                                        }
                                        Err(_) => break,
                                    }
                                }
                                _ = &mut exit_waiter => {
                                    // Exit status already sent; break reader loop so socket closes.
                                    break;
                                }
                                _ = &mut timeout_checker => {
                                    // Timeout occurred; break reader loop so socket closes.
                                    break;
                                }
                            }
                        }
                    });
                } else {
                    // No session socket; detach a waiter solely to log completion.
                    let log_file_wait = log_file.clone();
                    let session_start_no_socket = session_start;
                    let active_sessions_no_socket = active_sessions.clone();
                    tokio::spawn(async move {
                        let wait_result = child.wait().await;

                        // Unregister session immediately after child exits
                        active_sessions_no_socket.unregister(child_pid).await;

                        match wait_result {
                            Ok(status) => {
                                let code = session_exit_code(status);
                                let session_duration = session_start_no_socket.elapsed();

                                // Telemetry: Log exit status and total session duration
                                append_log(
                                    &log_file_wait,
                                    &format!(
                                        "[{}] child {} exited with status {} after {:.3}s",
                                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                                        child_pid,
                                        code,
                                        session_duration.as_secs_f64()
                                    ),
                                );

                                info!(
                                    operation = "sandbox_exit_no_socket",
                                    pid = %child_pid,
                                    exit_code = %code,
                                    session_duration_secs = %format!("{:.3}", session_duration.as_secs_f64()),
                                    "Sandboxed child process exited (no session socket)"
                                );
                            }
                            Err(err) => {
                                append_log(
                                    &log_file_wait,
                                    &format!(
                                        "[{}] failed waiting for child {}: {}",
                                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                                        child_pid,
                                        err
                                    ),
                                );

                                error!(
                                    operation = "sandbox_wait_error_no_socket",
                                    pid = %child_pid,
                                    error = %err,
                                    "Failed waiting for child process (no session socket)"
                                );
                            }
                        }
                    });
                }

                // Return immediately so the caller stays interactive; status will be handled later.
                let result = crate::types::MacosLaunchResult {
                    status: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    stdio_mode,
                };
                Response::AgentHarborFsLaunchResult(result)
            }
            Err(err) => {
                append_log(&log_file, &format!("launch failed at spawn: {err}"));
                Response::error(format!("failed to spawn: {err}"))
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[allow(dead_code)]
    async fn handle_launch_agentharborfs_sandbox(
        &self,
        _request: crate::types::MacosLaunchRequest,
    ) -> Response {
        Response::error("macOS launcher not available on this platform".to_string())
    }

    /// Run an approved, token-authorized privileged command (Sudo-Broker M7).
    ///
    /// This mirrors [`handle_launch_agentharborfs_sandbox`]'s stdio-mode handling
    /// (1=SCM_RIGHTS FDs, 2=daemon PTY, 3=client PTY slave) and its
    /// session-socket relay for `Signal`/`PtyResize`/`ExitStatus`, but WITHOUT
    /// the seatbelt/chroot sandboxing — the command runs *elevated*. The
    /// privilege-drop `setgid`/`setuid` is applied only when the target
    /// identity differs from the daemon's own euid/egid (so the daemon, when
    /// root, becomes the requested identity; when the target is the daemon's
    /// own identity — the unprivileged test path — no transition is attempted).
    ///
    /// Token validation + identity authorization happen in `process_request`
    /// before this is called.
    #[cfg(unix)]
    async fn handle_run_elevated(
        &self,
        request: crate::types::RunElevatedRequest,
        recv_fds: ReceivedFdGuard,
        active_sessions: ActiveSessions,
    ) -> Response {
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let session_start = std::time::Instant::now();

        let argv: Vec<String> = match request
            .argv
            .into_iter()
            .map(|b| String::from_utf8(b).map_err(|e| e.to_string()))
            .collect()
        {
            Ok(v) => v,
            Err(err) => return Response::error(format!("invalid argv: {err}")),
        };
        if argv.is_empty() {
            return Response::error("argv is empty".to_string());
        }

        let mut env: Vec<(String, String)> = match request
            .env
            .into_iter()
            .map(|(k, v)| {
                let ks = String::from_utf8(k).map_err(|e| e.to_string())?;
                let vs = String::from_utf8(v).map_err(|e| e.to_string())?;
                Ok((ks, vs))
            })
            .collect::<Result<Vec<_>, String>>()
        {
            Ok(env) => env,
            Err(err) => return Response::error(format!("invalid env: {err}")),
        };
        let mut arg0_override = None;
        env.retain(|(key, value)| {
            if key == RUN_ELEVATED_ARG0_ENV {
                arg0_override = Some(value.clone());
                false
            } else {
                true
            }
        });
        // SECURITY: the child runs outside any sandbox, so the request does
        // not steer it: its argv[0] may only name the authorised program, its
        // environment is the daemon's (`elevated_child_env`), and its working
        // directory is the requested one only when that is absolute and
        // reached with no symlink in any component (`open_elevated_cwd`); the
        // child enters it by descriptor.
        let arg0_override = match crate::elevation::bound_arg0(&argv[0], arg0_override.as_deref()) {
            Ok(arg0) => arg0,
            Err(msg) => {
                warn!(
                    operation = "run_elevated_denied",
                    requested_uid = request.run_as_uid,
                    reason = %msg,
                    "Rejected RunElevated: argv[0] override does not name the program"
                );
                return Response::error(msg);
            }
        };
        let env = crate::elevation::elevated_child_env(request.run_as_uid, &env);
        let cwd = match crate::elevation::open_elevated_cwd(&request.workdir) {
            Ok(cwd) => cwd,
            Err(msg) => {
                warn!(
                    operation = "run_elevated_denied",
                    requested_uid = request.run_as_uid,
                    reason = %msg,
                    "Rejected RunElevated: working directory not usable"
                );
                return Response::error(msg);
            }
        };
        let uid = request.run_as_uid;
        let gid = request.run_as_gid;
        let stdio_mode = request.stdio_mode;
        let fd_count = request.fd_count;
        let session_socket = request.session_socket.clone();
        let use_pty = stdio_mode == 2 && !session_socket.is_empty();

        // SAFETY: geteuid/getegid have no preconditions and cannot fail.
        let daemon_uid = unsafe { libc::geteuid() };
        let daemon_gid = unsafe { libc::getegid() };

        let mut cmd = daemon_command(&argv[0]);
        if let Some(arg0) = arg0_override.as_deref() {
            cmd.arg0(arg0);
        }
        if argv.len() > 1 {
            cmd.args(&argv[1..]);
        }

        let mut pty_master_fd: Option<libc::c_int> = None;
        let mut pty_reader: Option<tokio::io::ReadHalf<tokio::fs::File>> = None;
        let mut pty_writer: Option<tokio::io::WriteHalf<tokio::fs::File>> = None;

        if stdio_mode == 1 && fd_count >= 3 && recv_fds.as_slice().len() >= 3 {
            // Caller-provided stdio fds via SCM_RIGHTS.
            let stdio_fds = match duplicate_fds_for_child(recv_fds.as_slice(), 3) {
                Ok(fds) => fds,
                Err(err) => {
                    return Response::error(format!("failed to duplicate stdio fds: {err}"));
                }
            };
            // SAFETY: each fd was duplicated from an SCM_RIGHTS descriptor and
            // is owned here; `Stdio::from` takes ownership. The received
            // originals stay in `recv_fds` and are closed by its guard.
            unsafe {
                cmd.stdin(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[0],
                )));
                cmd.stdout(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[1],
                )));
                cmd.stderr(std::process::Stdio::from(std::fs::File::from_raw_fd(
                    stdio_fds[2],
                )));
            }
        } else if stdio_mode == 3 && fd_count >= 1 && !recv_fds.as_slice().is_empty() {
            // Client-owned PTY: we received the slave FD; the agent-side shim
            // owns the master and drives the terminal directly.
            let slave_fd = match duplicate_fd_for_child(recv_fds.as_slice()[0]) {
                Ok(fd) => fd,
                Err(err) => {
                    return Response::error(format!("failed to duplicate PTY slave fd: {err}"));
                }
            };
            let [slave_stdin, slave_stdout, slave_stderr] =
                match pty_slave_stdio_for_child(slave_fd) {
                    Ok(stdio) => stdio,
                    Err(err) => {
                        return Response::error(format!("failed to duplicate PTY stdio fd: {err}"));
                    }
                };
            cmd.stdin(std::process::Stdio::from(slave_stdin))
                .stdout(std::process::Stdio::from(slave_stdout))
                .stderr(std::process::Stdio::from(slave_stderr));
        } else if use_pty {
            // Daemon-owned PTY (mode 2): allocate a pair, give the slave to the
            // child and relay the master over the session socket.
            match nix::pty::openpty(None, None) {
                Ok(pty) => {
                    // SECURITY (SEC-720): see `mark_pty_cloexec`.
                    if let Err(err) = mark_pty_cloexec(&pty) {
                        return Response::error(format!("failed to set up PTY: {err}"));
                    }
                    let master_file: std::fs::File = pty.master.into();
                    pty_master_fd = Some(master_file.as_raw_fd());
                    let master_async = tokio::fs::File::from_std(master_file);
                    let (r, w) = tokio::io::split(master_async);
                    pty_reader = Some(r);
                    pty_writer = Some(w);

                    let slave_file: std::fs::File = pty.slave.into();
                    // `File::try_clone` duplicates with F_DUPFD_CLOEXEC.
                    let (slave_stdout, slave_stderr) =
                        match (slave_file.try_clone(), slave_file.try_clone()) {
                            (Ok(stdout), Ok(stderr)) => (stdout, stderr),
                            (Err(err), _) | (_, Err(err)) => {
                                return Response::error(format!(
                                    "failed to duplicate PTY stdio fd: {err}"
                                ));
                            }
                        };
                    cmd.stdin(std::process::Stdio::from(slave_file))
                        .stdout(std::process::Stdio::from(slave_stdout))
                        .stderr(std::process::Stdio::from(slave_stderr));
                }
                Err(_) => {
                    cmd.stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped());
                }
            }
        } else if session_socket.is_empty() {
            cmd.stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::inherit());
        } else {
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
        }

        cmd.env_clear();
        for (k, v) in env {
            cmd.env(k, v);
        }
        // SECURITY (SEC-720): the child keeps only its stdio: the first
        // hook of `cmd`, registered by `daemon_command`, marks every
        // descriptor above 2 close-on-exec. The child is handed nothing
        // above 2 on purpose: `cwd` below is used by `fchdir` before
        // `execve`, and close-on-exec does not close it.
        // Enter the checked working directory through its descriptor, so no
        // path is resolved again in the child. `cwd` lives until the spawn.
        let cwd_fd = cwd.as_raw_fd();
        // SAFETY: the closure runs in the forked child before `execve` and
        // calls only fchdir(2), which is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fchdir(cwd_fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        // Privilege transition (NO drop to a sandbox; we become the requested
        // identity). Only attempt setgid/setuid when the target differs from
        // the daemon's own identity, so the unprivileged test path (target ==
        // daemon euid) does not call setuid (which would EPERM as non-root).
        let need_setgid = gid != daemon_gid;
        let need_setuid = uid != daemon_uid;
        if need_setgid || need_setuid {
            // SAFETY: pre_exec runs in the forked child before exec. setgid
            // must precede setuid so we still have privilege to change the gid.
            unsafe {
                cmd.pre_exec(move || {
                    if need_setgid && libc::setgid(gid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if need_setuid && libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        match cmd.spawn() {
            Ok(mut child) => {
                let child_pid = child.id().unwrap_or_default();
                active_sessions.register(child_pid, None).await;

                info!(
                    operation = "run_elevated_spawn",
                    pid = %child_pid,
                    command = %argv[0],
                    uid = %uid,
                    gid = %gid,
                    stdio_mode = %stdio_mode,
                    "Elevated child process spawned"
                );

                if !session_socket.is_empty() {
                    let session_path =
                        String::from_utf8(session_socket.clone()).unwrap_or_default();
                    let stdout = child.stdout.take();
                    let stderr = child.stderr.take();
                    let mut stdin = child.stdin.take();
                    let mut pty_reader = pty_reader;
                    let pty_writer =
                        pty_writer.map(|w| std::sync::Arc::new(tokio::sync::Mutex::new(w)));
                    let pty_master_fd = pty_master_fd;
                    let active_sessions_relay = active_sessions.clone();

                    tokio::spawn(async move {
                        use ah_core::task_manager_wire::{CommandChunkPayload, TaskManagerMessage};
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        use tokio::net::UnixStream;
                        use tokio::sync::Mutex;

                        let mut child = child;
                        let stream = match UnixStream::connect(&session_path).await {
                            Ok(s) => s,
                            Err(err) => {
                                warn!(
                                    operation = "run_elevated_relay_connect_failed",
                                    pid = %child_pid,
                                    session_path = %session_path,
                                    error = %err,
                                    "Failed to connect to session socket; killing elevated child"
                                );
                                let _ = child.start_kill();
                                let _ = child.wait().await;
                                active_sessions_relay.unregister(child_pid).await;
                                return;
                            }
                        };

                        let (mut reader, writer) = stream.into_split();
                        let writer = std::sync::Arc::new(Mutex::new(writer));
                        let mut output_relay_handles = Vec::new();

                        if let Some(mut pr) = pty_reader.take() {
                            let w_clone = writer.clone();
                            output_relay_handles.push(tokio::spawn(async move {
                                let mut buf = [0u8; 4096];
                                loop {
                                    match pr.read(&mut buf).await {
                                        Ok(0) => break,
                                        Ok(n) => {
                                            let msg =
                                                TaskManagerMessage::PtyData(buf[..n].to_vec());
                                            let mut guard = w_clone.lock().await;
                                            if msg.write_to(&mut *guard).await.is_err() {
                                                break;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }));
                        } else {
                            if let Some(mut so) = stdout {
                                let w_clone = writer.clone();
                                output_relay_handles.push(tokio::spawn(async move {
                                    let mut buf = [0u8; 4096];
                                    loop {
                                        match so.read(&mut buf).await {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                let payload = CommandChunkPayload {
                                                    execution_id: Vec::new(),
                                                    stream: 0,
                                                    data: buf[..n].to_vec(),
                                                };
                                                let msg = TaskManagerMessage::CommandChunk(payload);
                                                let mut guard = w_clone.lock().await;
                                                if msg.write_to(&mut *guard).await.is_err() {
                                                    break;
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                }));
                            }
                            if let Some(mut se) = stderr {
                                let w_clone = writer.clone();
                                output_relay_handles.push(tokio::spawn(async move {
                                    let mut buf = [0u8; 4096];
                                    loop {
                                        match se.read(&mut buf).await {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                let payload = CommandChunkPayload {
                                                    execution_id: Vec::new(),
                                                    stream: 1,
                                                    data: buf[..n].to_vec(),
                                                };
                                                let msg = TaskManagerMessage::CommandChunk(payload);
                                                let mut guard = w_clone.lock().await;
                                                if msg.write_to(&mut *guard).await.is_err() {
                                                    break;
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                }));
                            }
                        }

                        let writer_for_exit = writer.clone();
                        let exit_waiter = tokio::spawn(async move {
                            let wait_result = child.wait().await;
                            for relay in output_relay_handles {
                                let _ = relay.await;
                            }
                            active_sessions_relay.unregister(child_pid).await;
                            if let Ok(status) = wait_result {
                                let code = session_exit_code(status);
                                info!(
                                    operation = "run_elevated_exit",
                                    pid = %child_pid,
                                    exit_code = %code,
                                    "Elevated child process exited"
                                );
                                let msg = TaskManagerMessage::ExitStatus(code as u32)
                                    .to_length_prefixed_bytes();
                                let mut guard = writer_for_exit.lock().await;
                                let _ = guard.write_all(&msg).await;
                            }
                        });
                        tokio::pin!(exit_waiter);

                        loop {
                            tokio::select! {
                                read_res = TaskManagerMessage::read_from(&mut reader) => {
                                    match read_res {
                                        Ok(TaskManagerMessage::InjectInput(bytes)) => {
                                            if let Some(writer) = pty_writer.as_ref() {
                                                let mut guard = writer.lock().await;
                                                let _ = guard.write_all(&bytes).await;
                                                let _ = guard.flush().await;
                                            } else if let Some(stdin) = stdin.as_mut() {
                                                let _ = stdin.write_all(&bytes).await;
                                                let _ = stdin.flush().await;
                                            }
                                        }
                                        Ok(TaskManagerMessage::Signal(sig)) => {
                                            // SAFETY: kill() with a pid and signal
                                            // number has no memory safety concerns.
                                            unsafe {
                                                let _ = libc::kill(child_pid as i32, sig as i32);
                                            }
                                        }
                                        Ok(TaskManagerMessage::PtyResize((cols, rows))) => {
                                            if let Some(fd) = pty_master_fd {
                                                let winsize = libc::winsize {
                                                    ws_row: rows,
                                                    ws_col: cols,
                                                    ws_xpixel: 0,
                                                    ws_ypixel: 0,
                                                };
                                                // SAFETY: fd is the PTY master we
                                                // own; TIOCSWINSZ reads winsize.
                                                unsafe {
                                                    let _ = libc::ioctl(
                                                        fd,
                                                        libc::TIOCSWINSZ,
                                                        &winsize,
                                                    );
                                                }
                                            }
                                        }
                                        Ok(_) => {
                                            // Other control messages are not
                                            // meaningful to an elevated child.
                                        }
                                        Err(_) => break,
                                    }
                                }
                                _ = &mut exit_waiter => break,
                            }
                        }
                    });
                } else {
                    let active_sessions_no_socket = active_sessions.clone();
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                        active_sessions_no_socket.unregister(child_pid).await;
                    });
                }

                let _ = session_start;
                Response::elevated_result(crate::types::ElevatedResult {
                    status: 0,
                    stdio_mode,
                })
            }
            Err(err) => Response::error(format!("failed to spawn elevated command: {err}")),
        }
    }
}

/// Which build of the daemon this is: the cargo feature `dev-test-daemon`,
/// fixed when the binary is compiled.
///
/// With no allowlist the validators fail closed. Two switches open them
/// instead ("default-open": snapshot, clone and destroy on any dataset or
/// path, as root): an explicit `--unrestricted`, and `AH_DEV_MODE=1` on a
/// per-user socket. They are for the checkout's test snapshots daemon
/// alone, so both exist only in a [`DaemonBuild::DevTest`] build, which
/// `scripts/start-ah-fs-snapshots-daemon.sh` (and
/// `scripts/build-fuse-test-binaries.sh`, which builds the same binary) asks
/// for. That daemon also passes both allowlists, and with an allowlist
/// neither switch is read. A [`DaemonBuild::Production`] build,
/// the default and the one every package and service ships, has neither: it
/// refuses to start with `--unrestricted` and reads `AH_DEV_MODE` as unset,
/// whatever the euid, the socket or the build channel
/// ([`startup_default_open`]). Before this gate every build honoured both, so
/// a packaged daemon that inherited `AH_DEV_MODE=1` from a dev shell served
/// any dataset or path to every client of a per-user socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonBuild {
    /// The default build: no default-open switch.
    Production,
    /// Built with the `dev-test-daemon` feature: `--unrestricted` and the
    /// `AH_DEV_MODE` default-open behave as they did before the gate.
    DevTest,
}

impl DaemonBuild {
    /// This binary's build.
    pub const CURRENT: Self = if cfg!(feature = "dev-test-daemon") {
        Self::DevTest
    } else {
        Self::Production
    };

    /// The build's name, as the daemon logs it at startup.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::DevTest => "dev-test",
        }
    }

    /// Whether this build has the default-open switches at all.
    const fn has_default_open_switches(self) -> bool {
        matches!(self, Self::DevTest)
    }
}

/// Whether a build of `channel` may carry the default-open switches of
/// `build`: a `release`-channel build (`AH_BUILD_CHANNEL=release`, every
/// release job and Nix release package) never may.
const fn build_allowed_in_channel(
    build: DaemonBuild,
    channel: ah_domain_types::BuildChannel,
) -> bool {
    !(build.has_default_open_switches()
        && matches!(channel, ah_domain_types::BuildChannel::Release))
}

// A release-channel build refuses the `dev-test-daemon` opt-in outright: it
// does not compile.
const _: () = assert!(
    build_allowed_in_channel(DaemonBuild::CURRENT, ah_domain_types::BUILD_CHANNEL),
    "the dev-test-daemon feature compiles the default-open switches into the root \
     snapshots daemon; a release-channel build (AH_BUILD_CHANNEL=release) must not enable it"
);

/// Why a production build refuses to start with `--unrestricted`.
const PRODUCTION_BUILD_REFUSES_UNRESTRICTED: &str = "--unrestricted is refused: this is a \
     production build of ah-fs-snapshots-daemon, which has no default-open mode, whoever runs \
     it. With no allowlist it fails CLOSED and rejects every snapshot, clone and destroy \
     request; confine it with --allowed-zfs-dataset / --allowed-btrfs-path instead. \
     --unrestricted and the AH_DEV_MODE default-open exist only in a build with the \
     dev-test-daemon cargo feature: the checkout's test daemon \
     (scripts/start-ah-fs-snapshots-daemon.sh).";

/// Decide once, at startup, whether the validators of this build
/// ([`DaemonBuild::CURRENT`]) are default-open for a daemon serving
/// `socket_path`, given `--unrestricted` (`unrestricted`) and `AH_DEV_MODE`
/// (`dev_mode`).
///
/// `Ok(true)`: default-open. `Ok(false)`: the validators fail closed until
/// an allowlist is configured. `Err`: the daemon must not start, and the
/// message says why (a production build given `--unrestricted`).
pub fn startup_default_open(
    unrestricted: bool,
    dev_mode: bool,
    socket_path: &Path,
) -> Result<bool, String> {
    startup_default_open_in(DaemonBuild::CURRENT, unrestricted, dev_mode, socket_path)
}

/// The decision behind [`startup_default_open`], with the build passed in so
/// both builds can be tested in either (as
/// `ah_domain_types::workspace::dev_mode_for` takes its channel). The euid
/// is deliberately not an input: a production build refuses `--unrestricted`
/// for root and for anyone else alike.
fn startup_default_open_in(
    build: DaemonBuild,
    unrestricted: bool,
    dev_mode: bool,
    socket_path: &Path,
) -> Result<bool, String> {
    if unrestricted && !build.has_default_open_switches() {
        return Err(PRODUCTION_BUILD_REFUSES_UNRESTRICTED.to_string());
    }
    Ok(unrestricted || dev_mode_default_open_for(build, dev_mode, socket_path))
}

/// The `unrestricted` opt-in as a `build` honours it when a [`DaemonState`]
/// is constructed: a dev-test build keeps it, a production build refuses it
/// (logged) and the validators fail closed. This covers library embedders,
/// which do not go through [`startup_default_open`].
fn honoured_unrestricted(build: DaemonBuild, unrestricted: bool) -> bool {
    if unrestricted && !build.has_default_open_switches() {
        error!(
            operation = "dataset_restriction",
            build = build.as_str(),
            "Refused unrestricted (default-open) mode: this production build has no \
             default-open mode, so the validators fail closed until an allowlist is configured"
        );
        return false;
    }
    unrestricted
}

/// Whether `AH_DEV_MODE` (`dev_mode`) opens the validators of a `build`
/// daemon serving `socket_path`: never in a production build, and in a
/// dev-test build only behind a per-user socket.
///
/// Default-open in dev mode is acceptable for the test daemon because it then
/// serves one user. A `release` build ignores `AH_DEV_MODE` when it resolves
/// its socket (`ah_domain_types::workspace::dev_mode_applies`), so in dev
/// mode it can serve the system-wide socket every user reaches (and a root
/// daemon binds it). There `AH_DEV_MODE` opens nothing; in a dev-test build an
/// explicit `--unrestricted` still does.
fn dev_mode_default_open_for(build: DaemonBuild, dev_mode: bool, socket_path: &Path) -> bool {
    build.has_default_open_switches()
        && dev_mode
        && !ah_domain_types::workspace::is_system_wide_snapshots_socket(socket_path)
}

/// `AH_DEV_MODE` as this build reads it outside socket resolution: a
/// production build reads it as unset. It is the default-open default of
/// [`DaemonState::new`], which knows no socket, and it selects the test
/// daemon's wording of a denial ([`allowlist_guidance`]).
fn dev_mode_in_this_build() -> bool {
    DaemonBuild::CURRENT.has_default_open_switches() && ah_domain_types::workspace::is_dev_mode()
}

/// Validate a ZFS dataset name's structure independently of any allowlist.
///
/// Rejects the lexical-bypass vectors: an empty name, a leading `/`
/// (absolute), any `..` component, and any byte outside the ZFS-legal
/// charset. A snapshot suffix (`@name`) and clone suffix (`-name`) are
/// permitted on the final component.
fn validate_zfs_dataset_name(dataset: &str) -> Result<(), String> {
    if dataset.is_empty() {
        return Err("ZFS dataset name is empty".to_string());
    }
    if dataset.starts_with('/') {
        return Err(format!(
            "ZFS dataset '{}' must not start with '/'; dataset names are not absolute paths.",
            dataset
        ));
    }
    // Split off an optional snapshot component (`pool/ds@snap`) so the
    // charset check covers both halves.
    let core = dataset;
    for component in core.split('/') {
        if component == ".." || component == "." {
            return Err(format!(
                "ZFS dataset '{}' contains a '.'/'..' component; traversal is not allowed.",
                dataset
            ));
        }
        if component.is_empty() {
            return Err(format!(
                "ZFS dataset '{}' contains an empty component (double slash).",
                dataset
            ));
        }
    }
    // ZFS legal charset: alphanumerics plus `_ - : . / @`.
    // (`@` separates snapshots, `/` separates child datasets.)
    for ch in dataset.chars() {
        let ok = ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.' | '/' | '@');
        if !ok {
            return Err(format!(
                "ZFS dataset '{}' contains an illegal character {:?}.",
                dataset, ch
            ));
        }
    }
    Ok(())
}

/// Canonicalize a path, falling back to canonicalizing the deepest
/// existing ancestor and re-appending the remaining (already
/// `..`-free) suffix. Used so containment checks work for not-yet-created
/// clone destinations while still resolving symlinks in existing prefixes.
fn canonicalize_best_effort(path: &std::path::Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut ancestor = path;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while let Some(parent) = ancestor.parent() {
        if let Some(name) = ancestor.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(c) = std::fs::canonicalize(parent) {
            let mut out = c;
            for name in suffix.iter().rev() {
                out.push(name);
            }
            return out;
        }
        ancestor = parent;
    }
    path.to_path_buf()
}

/// Explain what dropping every allowlist flag actually does.
///
/// This is deliberately colocated with [`unrestricted_required_msg`] so the
/// two operator-facing explanations of the same rule cannot drift apart: an
/// empty allowlist means "reject everything", and only a dev-test build's
/// `--unrestricted` (or dev mode) restores the legacy default-open behaviour
/// ([`DaemonBuild`]); a production build has no such switch. Guidance that
/// instead reads "remove all flags to disable restrictions" would send a
/// production operator looking for a way out of a daemon that is refusing
/// every request, and the only thing they would find is a default-open switch
/// their build refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowlistKind {
    Zfs,
    Btrfs,
}

/// How to widen the allowlist, addressed to whoever is actually running this
/// daemon. A development daemon (dev mode) is started by
/// `scripts/start-ah-fs-snapshots-daemon.sh` against the test filesystems; a
/// production daemon is a system service whose allowlist lives in its service
/// configuration, and telling its operator about test datasets and repository
/// scripts sends them nowhere.
fn allowlist_guidance(kind: AllowlistKind, dev_mode: bool) -> String {
    let (flag, nixos_option, what) = match kind {
        AllowlistKind::Zfs => ("--allowed-zfs-dataset", "allowedZfsDatasets", "dataset"),
        AllowlistKind::Btrfs => ("--allowed-btrfs-path", "allowedBtrfsPaths", "path"),
    };
    if dev_mode {
        let test_fs = match kind {
            AllowlistKind::Zfs => {
                "Tests should create repos inside the test dataset mount point (e.g. within \
                 AH_test_zfs/test_dataset) rather than creating separate ZFS pools or operating \
                 on host system datasets."
            }
            AllowlistKind::Btrfs => {
                "Tests should create repos inside the test Btrfs subvolume rather than creating \
                 separate Btrfs loop devices."
            }
        };
        format!(
            "This development daemon restricts snapshot operations to the test filesystems. \
             If you're writing a test, ensure it uses the test filesystem created by \
             'just create-test-filesystems'. {test_fs}\n\n\
             To change the allowed {what}s, modify the {flag} flags in \
             scripts/start-ah-fs-snapshots-daemon.sh."
        )
    } else {
        format!(
            "This daemon only operates on the {what}s its operator allowed. To allow this one, \
             add it to services.agent-harbor.snapshotDaemon.{nixos_option} (NixOS), or pass \
             {flag} in a drop-in for ah-fs-snapshots-daemon.service (native packages), then \
             restart the daemon."
        )
    }
}

/// What removing every allowlist flag does, in `build`: it names only the
/// default-open switches that build has.
fn removing_flags_guidance(build: DaemonBuild) -> &'static str {
    match build {
        DaemonBuild::Production => {
            " Removing every flag does NOT disable restrictions: with no allowlist the daemon \
             fails CLOSED and rejects every operation, and this production build has no \
             default-open mode (it refuses --unrestricted, and AH_DEV_MODE opens nothing). \
             Widen the allowlist instead."
        }
        DaemonBuild::DevTest => {
            " Removing every flag does NOT disable restrictions: with no allowlist the daemon \
             fails CLOSED and rejects every operation, unless it was started with \
             --unrestricted or in dev mode (AH_DEV_MODE=1). Prefer widening the allowlist over \
             opting into default-open."
        }
    }
}

/// Error message returned when a destroy/clone is attempted with no
/// allowlist configured and the daemon is not in unrestricted mode. Only a
/// dev-test `build` is told about `--unrestricted`: a production build
/// refuses to start with it.
fn unrestricted_required_msg(build: DaemonBuild, kind: &str, target: &str) -> String {
    match build {
        DaemonBuild::Production => format!(
            "Refusing {kind} operation on '{target}': no allowlist is configured, and a \
             production build of the daemon fails closed — pass --allowed-zfs-dataset / \
             --allowed-btrfs-path to confine operations to specific datasets/paths. This build \
             has no default-open mode."
        ),
        DaemonBuild::DevTest => format!(
            "Refusing {kind} operation on '{target}': no allowlist is configured and the daemon \
             is not running in unrestricted mode. The daemon fails closed — pass \
             --allowed-zfs-dataset / --allowed-btrfs-path to confine operations to specific \
             datasets/paths, or pass --unrestricted to explicitly opt into the legacy \
             default-open behaviour (only safe behind a trusted socket ACL; dev-test build \
             only)."
        ),
    }
}

impl Default for DaemonState {
    fn default() -> Self {
        Self::new(
            "info".to_string(),
            false,
            get_log_directory(),
            vec![],
            vec![],
        )
    }
}

/// Get the standard log directory for the current user.
///
/// Delegates to `DaemonPaths::default().log_dir()`, which handles:
/// - Platform-specific defaults (Linux vs macOS)
/// - Worktree isolation in dev mode
/// - `AH_FS_SNAPSHOTS_LOG_DIR` env var override
///
/// Ensures the directory exists before returning.
pub fn get_log_directory() -> std::path::PathBuf {
    // Allow callers/tests to override the log directory (useful in unprivileged runs).
    if let Ok(dir) = std::env::var("AH_FS_SNAPSHOTS_LOG_DIR") {
        let path = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&path);
        return path;
    }

    let user_home = resolve_user_home();
    let mut log_dir = user_home;

    #[cfg(target_os = "macos")]
    {
        log_dir.push("Library");
        log_dir.push("Logs");
        log_dir.push("agent-harbor");
    }

    #[cfg(not(target_os = "macos"))]
    {
        if log_dir.as_os_str().is_empty() {
            log_dir = std::path::PathBuf::from("/tmp");
        }
        log_dir.push(".local");
        log_dir.push("state");
        log_dir.push("agent-harbor");
    }

    // Ensure the directory exists
    std::fs::create_dir_all(&log_dir).ok();

    log_dir
}

fn resolve_user_home() -> std::path::PathBuf {
    if let Ok(sudo_user) = std::env::var("SUDO_USER") {
        if let Ok(home_override) = std::env::var(format!("HOME_{}", sudo_user)) {
            return std::path::PathBuf::from(home_override);
        }

        #[cfg(target_os = "macos")]
        {
            return std::path::PathBuf::from(format!("/Users/{sudo_user}"));
        }

        #[cfg(not(target_os = "macos"))]
        {
            return std::path::PathBuf::from(format!("/home/{sudo_user}"));
        }
    }

    std::env::var("HOME").map(std::path::PathBuf::from).unwrap_or_default()
}

#[cfg(all(test, unix))]
mod server_lifecycle_tests {
    use super::*;
    use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
    use std::io::IoSlice;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::net::UnixStream as StdUnixStream;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_test_log(test_name: &str) -> PathBuf {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crate manifest directory has a repository root");
        let directory = repository_root.join("target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&directory).expect("create server lifecycle test-log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates UNIX_EPOCH")
            .as_nanos();
        directory.join(format!("{test_name}-{}-{nanos}.log", std::process::id()))
    }

    fn write_diagnostics(log_path: &Path, diagnostics: &str) -> String {
        std::fs::write(log_path, diagnostics).expect("write server lifecycle diagnostics");
        let size = std::fs::metadata(log_path).expect("stat server lifecycle diagnostics").len();
        format!("log={} size={size} bytes", log_path.display())
    }

    fn test_state(log_directory: &Path) -> Arc<DaemonState> {
        Arc::new(DaemonState::new_any_build(
            "info".to_string(),
            false,
            log_directory.to_path_buf(),
            vec![],
            vec![],
            true,
        ))
    }

    fn test_server(log_directory: &Path) -> DaemonServer {
        DaemonServer {
            socket_path: log_directory.join("unused.sock"),
            listener: None,
            state: test_state(log_directory),
            active_sessions: ActiveSessions::new(),
            client_tasks: JoinSet::new(),
            shutdown: CancellationToken::new(),
            listener_origin: ListenerOrigin::ServiceManager,
            replacement: None,
            replacement_listener: None,
            replacement_reporter: Default::default(),
            idle_exit_after: None,
            exited_idle: false,
        }
    }

    fn send_frame_with_fd(socket: &StdUnixStream, frame: &[u8], fd: &OwnedFd) {
        let iov = [IoSlice::new(frame)];
        let rights = [fd.as_raw_fd()];
        let control = [ControlMessage::ScmRights(&rights)];
        let sent = sendmsg::<()>(socket.as_raw_fd(), &iov, &control, MsgFlags::empty(), None)
            .expect("send request and SCM_RIGHTS descriptor");
        assert_eq!(sent, frame.len(), "sendmsg wrote a partial test frame");
    }

    fn set_nonblocking(fd: &OwnedFd) {
        // SAFETY: fcntl only inspects and updates flags on this valid test fd.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        assert_ne!(flags, -1, "read pipe F_GETFL failed");
        // SAFETY: fd is valid and O_NONBLOCK is supported for pipes.
        let result =
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) };
        assert_ne!(result, -1, "read pipe F_SETFL failed");
    }

    async fn wait_for_pipe_eof(fd: &OwnedFd, wait_limit: Duration) -> std::io::Result<()> {
        set_nonblocking(fd);
        let deadline = Instant::now() + wait_limit;
        loop {
            let mut byte = [0_u8; 1];
            // SAFETY: fd is a valid pipe reader and byte provides one writable
            // byte for the duration of the syscall.
            let read = unsafe { libc::read(fd.as_raw_fd(), byte.as_mut_ptr().cast(), byte.len()) };
            if read == 0 {
                return Ok(());
            }
            if read > 0 {
                return Err(std::io::Error::other(
                    "unexpected data arrived on descriptor-lifetime test pipe",
                ));
            }
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "received SCM_RIGHTS descriptor still owns the pipe write end",
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn socket_pair() -> (UnixStream, StdUnixStream) {
        let (server, client) = StdUnixStream::pair().expect("create Unix socket pair");
        server.set_nonblocking(true).expect("make server socket nonblocking");
        (
            UnixStream::from_std(server).expect("register test socket with Tokio"),
            client,
        )
    }

    /// An already-observed handler panic must remain in the shutdown result
    /// even when a later handler makes the bounded drain time out.
    #[tokio::test]
    async fn drain_client_tasks_retains_join_error_when_later_task_times_out() {
        let log_path =
            unique_test_log("drain-client-tasks-retains-join-error-when-later-task-times-out");
        let temp = tempfile::tempdir().expect("create server lifecycle tempdir");
        let mut server = test_server(temp.path());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        server.client_tasks.spawn(async move {
            let _ = started_tx.send(());
            panic!("intentional client-handler panic for drain regression");
        });
        started_rx.await.expect("panic task started");
        tokio::task::yield_now().await;
        server.client_tasks.spawn(std::future::pending());

        let mut errors = Vec::new();
        let drained = server.drain_client_tasks(Duration::from_millis(50), &mut errors).await;
        server.client_tasks.abort_all();
        while server.client_tasks.join_next().await.is_some() {}
        let diagnostics = format!("drained={drained}\nerrors={errors:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert!(
            !drained,
            "pending handler unexpectedly drained; {failure_context}"
        );
        assert!(
            errors.iter().any(|error| error.contains("client handler task failed")),
            "earlier join error was discarded by timeout: {errors:?}; {failure_context}"
        );
    }

    /// FDs attached to a request variant that does not consume descriptors
    /// must close as soon as request processing completes.
    #[tokio::test]
    async fn received_fd_is_closed_after_fdless_request() {
        let log_path = unique_test_log("received-fd-is-closed-after-fdless-request");
        let temp = tempfile::tempdir().expect("create server lifecycle tempdir");
        let (server_socket, client_socket) = socket_pair().await;
        let (read_end, write_end) = nix::unistd::pipe().expect("create descriptor test pipe");
        let request = encode_ssz(&Request::ping());
        let mut frame = (request.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&request);
        send_frame_with_fd(&client_socket, &frame, &write_end);
        drop(write_end);

        let result = timeout(
            Duration::from_secs(2),
            handle_client(
                test_state(temp.path()),
                server_socket,
                ActiveSessions::new(),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("fdless request handler timed out");
        let eof_result = wait_for_pipe_eof(&read_end, Duration::from_secs(1)).await;
        let diagnostics = format!("handler_result={result:?}\npipe_eof={eof_result:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert!(
            result.is_ok(),
            "fdless request handler failed; {failure_context}"
        );
        assert!(
            eof_result.is_ok(),
            "attached descriptor leaked; {failure_context}"
        );
    }

    /// The `FD_CLOEXEC` flag of a descriptor in this process.
    fn is_cloexec(fd: std::os::unix::io::RawFd) -> bool {
        // SAFETY: F_GETFD only reads the descriptor flags of `fd`.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(
            flags >= 0,
            "F_GETFD({fd}) failed: {}",
            std::io::Error::last_os_error()
        );
        flags & libc::FD_CLOEXEC != 0
    }

    /// Audit SEC-720, layer 1: a descriptor a client passes with SCM_RIGHTS is
    /// close-on-exec as soon as the daemon holds it, so a child spawned for
    /// another request cannot inherit it.
    #[test]
    fn contain_fd_received_descriptor_is_close_on_exec() {
        let log_path = unique_test_log("contain-fd-received-descriptor-is-close-on-exec");
        let (receiver, sender) = StdUnixStream::pair().expect("create Unix socket pair");
        let passed: OwnedFd = std::fs::File::open("/dev/null").expect("open /dev/null").into();
        // The client sends the frame and its descriptors in one sendmsg
        // (`send_request_with_fds_inner` in client.rs).
        send_frame_with_fd(&sender, b"request", &passed);

        let mut buf = [0_u8; 64];
        let (bytes, received) =
            recv_request_chunk(receiver.as_raw_fd(), &mut buf).expect("receive request chunk");
        let fds = received.as_slice().to_vec();
        let cloexec: Vec<bool> = fds.iter().map(|fd| is_cloexec(*fd)).collect();
        let diagnostics = format!("bytes={bytes}\nfds={fds:?}\ncloexec={cloexec:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert_eq!(&buf[..bytes], b"request", "{failure_context}");
        assert_eq!(
            fds.len(),
            1,
            "the descriptor was not received; {failure_context}"
        );
        assert!(
            cloexec[0],
            "a received descriptor is inheritable by any child the daemon spawns; {failure_context}"
        );
    }

    /// Audit SEC-720, layer 2: the copy of a received descriptor made for a
    /// child's stdio is close-on-exec until std copies it onto 0/1/2 in
    /// that child.
    #[test]
    fn contain_fd_duplicate_for_child_is_close_on_exec() {
        use std::os::fd::FromRawFd;

        let log_path = unique_test_log("contain-fd-duplicate-for-child-is-close-on-exec");
        let original = std::fs::File::open("/dev/null").expect("open /dev/null");
        let duped = duplicate_fd_for_child(original.as_raw_fd()).expect("duplicate descriptor");
        // SAFETY: `duped` is a fresh descriptor owned by nothing else.
        let duped = unsafe { OwnedFd::from_raw_fd(duped) };
        let cloexec = is_cloexec(duped.as_raw_fd());
        let diagnostics = format!("duped={duped:?}\ncloexec={cloexec}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert!(
            cloexec,
            "a stdio copy waiting for one child is inheritable by any other; {failure_context}"
        );
    }

    /// Audit SEC-720: the three stdio descriptors made from a PTY slave in
    /// stdio mode 3 (`pty_slave_stdio_for_child`) are all close-on-exec until
    /// std copies them onto 0/1/2 in the child they are meant for.
    #[test]
    fn contain_fd_pty_slave_stdio_copies_are_close_on_exec() {
        let log_path = unique_test_log("contain-fd-pty-slave-stdio-copies-are-close-on-exec");
        let slave = std::fs::File::open("/dev/null").expect("open /dev/null");
        let slave_fd = duplicate_fd_for_child(slave.as_raw_fd()).expect("duplicate stand-in");
        drop(slave);
        let stdio = pty_slave_stdio_for_child(slave_fd).expect("make PTY stdio");
        let fds: Vec<std::os::unix::io::RawFd> =
            stdio.iter().map(|file| file.as_raw_fd()).collect();
        let cloexec: Vec<bool> = fds.iter().map(|fd| is_cloexec(*fd)).collect();
        let diagnostics = format!("slave_fd={slave_fd}\nfds={fds:?}\ncloexec={cloexec:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);
        // The `File`s close the three descriptors.
        drop(stdio);

        assert_eq!(
            fds[0], slave_fd,
            "stdin is the slave itself; {failure_context}"
        );
        assert!(
            fds[1] != fds[0] && fds[2] != fds[0] && fds[1] != fds[2],
            "stdout and stderr must be independent copies; {failure_context}"
        );
        assert!(
            cloexec.iter().all(|flag| *flag),
            "a PTY stdio copy waiting for one child is inheritable by any other; \
             {failure_context}"
        );
    }

    /// Audit SEC-720: `mark_pty_cloexec` makes both ends of a PTY pair the
    /// daemon allocates with openpty(3) close-on-exec. The flag is cleared
    /// first, so the test does not depend on what openpty does by itself.
    #[test]
    fn contain_fd_openpty_pair_is_marked_close_on_exec() {
        let log_path = unique_test_log("contain-fd-openpty-pair-is-marked-close-on-exec");
        let pty = nix::pty::openpty(None, None).expect("allocate PTY pair");
        let fds = [pty.master.as_raw_fd(), pty.slave.as_raw_fd()];
        for fd in fds {
            // SAFETY: F_SETFD changes only the descriptor flags of `fd`,
            // which `pty` owns.
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
            assert_eq!(
                rc,
                0,
                "clear FD_CLOEXEC on {fd}: {}",
                std::io::Error::last_os_error()
            );
        }
        let cleared: Vec<bool> = fds.iter().map(|fd| is_cloexec(*fd)).collect();
        let result = mark_pty_cloexec(&pty);
        let marked: Vec<bool> = fds.iter().map(|fd| is_cloexec(*fd)).collect();
        let diagnostics =
            format!("fds={fds:?}\ncleared={cleared:?}\nresult={result:?}\nmarked={marked:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert!(result.is_ok(), "mark_pty_cloexec failed; {failure_context}");
        assert_eq!(
            cleared,
            [false, false],
            "the flag was not cleared; {failure_context}"
        );
        assert_eq!(
            marked,
            [true, true],
            "an end of the daemon's PTY pair is inheritable by any child; {failure_context}"
        );
    }

    /// An FD received with a truncated frame remains owned by the decoder and
    /// closes when the incomplete-body error exits the client handler.
    #[tokio::test]
    async fn received_fd_is_closed_when_request_body_is_incomplete() {
        let log_path = unique_test_log("received-fd-is-closed-when-request-body-is-incomplete");
        let temp = tempfile::tempdir().expect("create server lifecycle tempdir");
        let (server_socket, client_socket) = socket_pair().await;
        let (read_end, write_end) = nix::unistd::pipe().expect("create descriptor test pipe");
        let mut incomplete_frame = 16_u32.to_be_bytes().to_vec();
        incomplete_frame.push(0);
        send_frame_with_fd(&client_socket, &incomplete_frame, &write_end);
        drop(write_end);
        drop(client_socket);

        let result = timeout(
            Duration::from_secs(2),
            handle_client(
                test_state(temp.path()),
                server_socket,
                ActiveSessions::new(),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("incomplete request handler timed out");
        let eof_result = wait_for_pipe_eof(&read_end, Duration::from_secs(1)).await;
        let diagnostics = format!("handler_result={result:?}\npipe_eof={eof_result:?}\n");
        let failure_context = write_diagnostics(&log_path, &diagnostics);

        assert!(
            result.is_err(),
            "truncated frame was accepted; {failure_context}"
        );
        assert!(
            eof_result.is_ok(),
            "descriptor from truncated frame leaked; {failure_context}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::types::MacosLaunchRequest;
    use std::os::unix::ffi::OsStrExt;
    use tokio::net::UnixListener;

    fn base_request() -> MacosLaunchRequest {
        MacosLaunchRequest {
            argv: vec![b"/bin/echo".to_vec(), b"hi".to_vec()],
            env: Vec::new(),
            workdir: b"/".to_vec(),
            chroot: Vec::new(),
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            allow_read: Vec::new(),
            allow_write: Vec::new(),
            allow_exec: Vec::new(),
            deny_read: Vec::new(),
            allow_unix_sockets: Vec::new(),
            allow_network: false,
            allow_file_map: false,
            mmap_exec_policy: 0,
            mmap_exec_allowlist: Vec::new(),
            harden_process: false,
            session_socket: Vec::new(),
            stdio_mode: 0,
            fd_count: 0,
            apply_seatbelt: true,
            apply_chroot: true,
        }
    }

    /// Verifies that child exit status is published to the session socket.
    #[tokio::test]
    async fn exit_status_is_published_to_session_socket() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let sock_path = tmp.path().join("sess.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind");

        // Accept in background: single connection carries stdout and exit status.
        let accept_fut = tokio::spawn(async move {
            use ah_core::task_manager_wire::TaskManagerMessage;
            use std::time::Duration;
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("accept timeout")
                .expect("accept");
            let first = TaskManagerMessage::read_from(&mut stream).await.expect("read1");
            let second = TaskManagerMessage::read_from(&mut stream).await.expect("read2");
            (first, second)
        });

        let mut req = base_request();
        req.session_socket = sock_path.as_os_str().as_bytes().to_vec();
        req.allow_exec = vec![b"/bin".to_vec(), b"/usr/bin".to_vec()];
        req.allow_read = vec![b"/".to_vec()];
        req.allow_write = vec![std::env::temp_dir().as_os_str().as_bytes().to_vec()];

        let daemon = DaemonState::new(
            "info".to_string(),
            false,
            get_log_directory(),
            vec![],
            vec![],
        );
        let active_sessions = ActiveSessions::new();
        let resp = daemon
            .handle_launch_agentharborfs_sandbox(
                req,
                ReceivedFdGuard::new(Vec::new()),
                active_sessions,
            )
            .await;
        // Response should be success even though child may still be running briefly.
        match resp {
            Response::AgentHarborFsLaunchResult(_) => {}
            other => panic!("unexpected response {:?}", other),
        }

        let (first, second) = accept_fut.await.expect("join");
        match first {
            ah_core::task_manager_wire::TaskManagerMessage::CommandChunk(chunk) => {
                assert_eq!(chunk.stream, 0);
                assert_eq!(chunk.data, b"hi\n".to_vec());
            }
            other => panic!("unexpected first msg {:?}", other),
        }
        match second {
            ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code) => assert_eq!(code, 0),
            other => panic!("unexpected second msg {:?}", other),
        }
    }

    /// The daemon's sandboxed workload is marked as running in an agent's
    /// sandbox (`AH_AGENT_SANDBOX=1`, SDS3 § "The sandbox marker"), over a
    /// value the request carries: the request's environment is the
    /// workload's whole environment, and the marker comes after it.
    #[tokio::test]
    async fn the_sandboxed_workload_is_marked_over_the_requests_environment() {
        use ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV;
        let tmp = tempfile::tempdir().expect("tmpdir");
        let sock_path = tmp.path().join("sess.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let accept_fut = tokio::spawn(async move {
            use ah_core::task_manager_wire::TaskManagerMessage;
            use std::time::Duration;
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("accept timeout")
                .expect("accept");
            let mut stdout = Vec::new();
            loop {
                match TaskManagerMessage::read_from(&mut stream).await.expect("read") {
                    TaskManagerMessage::CommandChunk(chunk) if chunk.stream == 0 => {
                        stdout.extend_from_slice(&chunk.data)
                    }
                    TaskManagerMessage::ExitStatus(code) => return (stdout, code),
                    _ => {}
                }
            }
        });

        let mut req = base_request();
        req.argv = vec![
            b"/bin/sh".to_vec(),
            b"-c".to_vec(),
            format!("printf 'marker=%s' \"${{{AGENT_SANDBOX_ENV}-unset}}\"").into_bytes(),
        ];
        req.env = vec![(AGENT_SANDBOX_ENV.as_bytes().to_vec(), b"0".to_vec())];
        req.session_socket = sock_path.as_os_str().as_bytes().to_vec();
        req.allow_exec = vec![b"/bin".to_vec(), b"/usr".to_vec(), b"/System".to_vec()];
        req.allow_read = vec![b"/".to_vec()];

        let daemon = DaemonState::new(
            "info".to_string(),
            false,
            get_log_directory(),
            vec![],
            vec![],
        );
        let resp = daemon
            .handle_launch_agentharborfs_sandbox(
                req,
                ReceivedFdGuard::new(Vec::new()),
                ActiveSessions::new(),
            )
            .await;
        assert!(
            matches!(resp, Response::AgentHarborFsLaunchResult(_)),
            "unexpected response {resp:?}"
        );
        let (stdout, code) = accept_fut.await.expect("join");
        assert_eq!(code, 0, "the workload failed");
        assert_eq!(String::from_utf8_lossy(&stdout), "marker=1");
    }

    /// Verifies that signals sent via session socket terminate the child process.
    #[tokio::test]
    async fn signal_terminates_child_via_session_socket() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let sock_path = tmp.path().join("sess.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind");

        // Accept in background: single connection carries stdout and exit status; we inject a signal over it.
        let accept_fut = tokio::spawn(async move {
            use ah_core::task_manager_wire::TaskManagerMessage;
            use std::time::Duration;
            use tokio::io::AsyncWriteExt;
            let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("accept timeout")
                .expect("accept");
            let (mut reader, mut writer) = stream.into_split();

            // Send SIGTERM shortly after connection to terminate the child.
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let msg = TaskManagerMessage::Signal(15).to_length_prefixed_bytes();
                let _ = writer.write_all(&msg).await;
            });

            // Read the exit status (sleep produces no stdout).
            TaskManagerMessage::read_from(&mut reader).await.expect("read status")
        });

        let mut req = base_request();
        req.argv = vec![b"/bin/sleep".to_vec(), b"5".to_vec()];
        req.session_socket = sock_path.as_os_str().as_bytes().to_vec();
        req.allow_exec = vec![b"/bin".to_vec(), b"/usr/bin".to_vec()];
        req.allow_read = vec![b"/".to_vec()];
        req.allow_write = vec![std::env::temp_dir().as_os_str().as_bytes().to_vec()];

        let daemon = DaemonState::new(
            "info".to_string(),
            false,
            get_log_directory(),
            vec![],
            vec![],
        );
        let active_sessions = ActiveSessions::new();
        let resp = daemon
            .handle_launch_agentharborfs_sandbox(
                req,
                ReceivedFdGuard::new(Vec::new()),
                active_sessions,
            )
            .await;
        match resp {
            Response::AgentHarborFsLaunchResult(_) => {}
            other => panic!("unexpected response {:?}", other),
        }

        let msg = accept_fut.await.expect("join");
        match msg {
            ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code) => {
                // Killed by SIGTERM: the shell's `128 + 15`, not `-1`.
                assert_eq!(code, 128 + 15);
            }
            other => panic!("unexpected second msg {:?}", other),
        }
    }
}

#[cfg(all(test, unix))]
mod session_exit_code_tests {
    use super::session_exit_code;
    use std::os::unix::process::ExitStatusExt as _;

    /// A child's own exit code is reported as is, and a child killed by a
    /// signal as `128 + N`, not as an invented `-1` (which the `u32` wire
    /// field carried as `4294967295`).
    #[test]
    fn a_signalled_child_reports_128_plus_its_signal() {
        // `from_raw` takes a raw `wait(2)` status: exit code in bits 8-15,
        // terminating signal in the low 7 bits.
        assert_eq!(session_exit_code(std::process::ExitStatus::from_raw(0)), 0);
        assert_eq!(
            session_exit_code(std::process::ExitStatus::from_raw(7 << 8)),
            7
        );
        assert_eq!(
            session_exit_code(std::process::ExitStatus::from_raw(libc::SIGTERM)),
            128 + libc::SIGTERM
        );
        assert_eq!(
            session_exit_code(std::process::ExitStatus::from_raw(libc::SIGKILL)),
            128 + libc::SIGKILL
        );
    }
}

/// Cross-platform security regression tests that do not depend on the
/// macOS-only sandbox trampoline. These run on Linux (and macOS) so
/// the fix for the privilege-escalation attack against
/// `LaunchAgentHarborFsSandbox` and the world-writable socket regression is
/// covered by CI on Linux too.
#[cfg(all(test, unix))]
mod security_regression_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tempfile::tempdir;

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    /// Attack scenario captured as a test:
    ///
    /// A local user (peer_uid != 0) connects to the snapshots daemon
    /// and asks it to launch a sandboxed process with `uid = 0`. When
    /// the daemon runs as the macOS LaunchDaemon (uid 0) this would
    /// otherwise hand the attacker a root shell via the trampoline's
    /// `setuid(0)` pre_exec hook (`crates/ah-fs-snapshots-daemon/src/
    /// server.rs::handle_launch_agentharborfs_sandbox`).
    ///
    /// `authorize_requested_identity` must refuse this regardless of what
    /// later seatbelt / chroot defenses are configured to do.
    #[test]
    fn rejects_uid_escalation_from_non_root_peer() {
        // Attacker is a regular user (uid 1000) but asks to run as
        // uid 0 (root). The daemon must refuse before it ever reaches
        // the macOS-only handler.
        let peer = Some(PeerCred::new(1000, 1000));
        let result = authorize_requested_identity("LaunchAgentHarborFsSandbox", 0, 0, peer);
        let msg = result.expect_err("uid escalation to root must be denied for non-root peer");
        assert!(
            msg.contains("LaunchAgentHarborFsSandbox refused"),
            "error must explain the denial: {}",
            msg
        );
        // Asking for uid 0 while keeping the peer's own group is no better.
        assert!(
            authorize_requested_identity("MountAgentHarborFsFuse", 0, 1000, peer).is_err(),
            "uid 0 with the peer's gid must be denied"
        );
    }

    #[test]
    fn rejects_uid_escalation_to_other_user() {
        // Attacker (uid 1000) asks to act as another user (uid 1001).
        // Still an escalation/impersonation: must be refused.
        let peer = Some(PeerCred::new(1000, 1000));
        for request in ["MountAgentHarborFsFuse", "MountAgentHarborFsInterpose"] {
            let msg = authorize_requested_identity(request, 1001, 1000, peer)
                .expect_err("another user's uid must be denied");
            assert!(
                msg.starts_with(&format!("{request} refused")) && msg.contains("peer uid 1000"),
                "error must name the request and the peer: {msg}"
            );
        }
    }

    #[test]
    fn rejects_group_the_peer_does_not_hold() {
        // The peer's own uid with a group it is not in (root's, or another
        // user's primary group) would let a FUSE host or interpose daemon
        // run with that group: refused.
        let peer = Some(PeerCred::new(1000, 1000).with_supplementary_gids(&[27, 100]));
        for foreign_gid in [0, 1001] {
            let msg = authorize_requested_identity(
                "MountAgentHarborFsInterposeWithHints",
                1000,
                foreign_gid,
                peer,
            )
            .expect_err("a group the peer does not hold must be denied");
            assert!(
                msg.contains(&format!("does not hold requested gid {foreign_gid}")),
                "error must explain the group denial: {msg}"
            );
        }
    }

    #[test]
    fn allows_peer_acting_as_self() {
        // Legitimate use: a non-root peer asks the daemon to act as its own
        // uid with its primary group, or with a supplementary group the
        // kernel reported for it.
        let peer = Some(PeerCred::new(1000, 1000).with_supplementary_gids(&[27, 100]));
        assert!(
            authorize_requested_identity("LaunchAgentHarborFsSandbox", 1000, 1000, peer).is_ok()
        );
        assert!(authorize_requested_identity("MountAgentHarborFsFuse", 1000, 100, peer).is_ok());
        assert!(authorize_requested_identity("RegisterDecisionToken", 1000, 27, peer).is_ok());
    }

    #[test]
    fn allows_root_peer_to_impersonate() {
        // A root-authenticated peer can already exec arbitrary
        // processes; permitting impersonation through the daemon does not
        // increase its authority.
        let peer = Some(PeerCred::new(0, 0));
        assert!(authorize_requested_identity("MountAgentHarborFsFuse", 1000, 1000, peer).is_ok());
        assert!(authorize_requested_identity("MountAgentHarborFsInterpose", 0, 0, peer).is_ok());
        assert!(authorize_requested_identity("RegisterDecisionToken", 1001, 5, peer).is_ok());
    }

    #[test]
    fn rejects_unverified_peer_requesting_escalation() {
        // If we can't read peer creds, the only safe behavior is to
        // refuse any identity that isn't the daemon's own. Whatever the
        // daemon's own euid is, asking for `daemon_uid + 1` must
        // always be refused, and so must the daemon's uid paired with a
        // group the daemon does not hold.
        // SAFETY: geteuid/getegid have no preconditions and cannot fail.
        let (daemon_uid, daemon_gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let escalation_target = daemon_uid.wrapping_add(1);
        assert!(
            authorize_requested_identity(
                "MountAgentHarborFsFuse",
                escalation_target,
                daemon_gid,
                None
            )
            .is_err()
        );
        assert!(
            authorize_requested_identity("MountAgentHarborFsFuse", daemon_uid, daemon_gid, None)
                .is_ok(),
            "the daemon's own identity is no privilege change"
        );
        // A gid no process on the host plausibly holds.
        let foreign_gid = u32::MAX - 7;
        assert!(
            !daemon_holds_gid(foreign_gid),
            "test premise: daemon does not hold {foreign_gid}"
        );
        assert!(
            authorize_requested_identity("MountAgentHarborFsFuse", daemon_uid, foreign_gid, None)
                .is_err()
        );
    }

    #[test]
    fn peer_groups_keep_at_most_capacity_and_never_invent_a_group() {
        let many: Vec<u32> = (1..=(PeerGroups::CAPACITY as u32 + 10)).collect();
        let groups = PeerGroups::from_slice(&many);
        assert!(groups.contains(1));
        assert!(groups.contains(PeerGroups::CAPACITY as u32));
        // Truncation drops groups (a refusal), it never adds one.
        assert!(!groups.contains(PeerGroups::CAPACITY as u32 + 1));
        assert!(
            !PeerGroups::EMPTY.contains(0),
            "an empty set does not hold gid 0"
        );
    }

    /// The connection's real supplementary groups reach the authoriser: a
    /// socketpair's peer is this process, so SO_PEERGROUPS must report the
    /// same set as getgroups(2).
    #[cfg(target_os = "linux")]
    #[test]
    fn so_peergroups_reports_this_process_groups() {
        use std::os::unix::io::AsRawFd;
        let (left, _right) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let groups = peer_supplementary_groups(left.as_raw_fd())
            .expect("SO_PEERGROUPS is supported on the kernels the daemon targets");
        // SAFETY: a zero-length call only returns the group count.
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        assert!(count >= 0, "getgroups failed");
        let mut own = vec![0 as libc::gid_t; count as usize];
        // SAFETY: `own` has room for exactly `count` entries.
        let filled = unsafe { libc::getgroups(count, own.as_mut_ptr()) };
        assert!(filled >= 0, "getgroups failed");
        for gid in own.iter().take((filled as usize).min(PeerGroups::CAPACITY)) {
            assert!(groups.contains(*gid), "peer groups miss {gid}");
        }
        for gid in &groups.gids[..groups.len] {
            assert!(
                daemon_holds_gid(*gid),
                "peer groups report {gid}, which this process lacks"
            );
        }
    }

    fn test_chroot_staging_root() -> PathBuf {
        sandbox_chroot_staging_roots()
            .into_iter()
            .next()
            .expect("sandbox chroot staging roots always include the default")
    }

    fn sandbox_chroot_tempdir() -> tempfile::TempDir {
        let root = test_chroot_staging_root();
        std::fs::create_dir_all(&root).expect("create test chroot staging root");
        tempfile::Builder::new()
            .prefix(SANDBOX_CHROOT_ENTRY_PREFIX)
            .tempdir_in(root)
            .expect("create sandbox chroot tempdir")
    }

    #[test]
    fn chroot_cleanup_authorizer_accepts_configured_staging_child() {
        let chroot = sandbox_chroot_tempdir();
        let authorized = authorize_chroot_cleanup_path(&chroot.path().join("."))
            .expect("configured staging child should be authorized");

        assert_eq!(authorized, chroot.path().canonicalize().unwrap());
    }

    #[test]
    fn chroot_cleanup_authorizer_rejects_staging_root_itself() {
        let root = test_chroot_staging_root();
        std::fs::create_dir_all(&root).expect("create test chroot staging root");

        let err = authorize_chroot_cleanup_path(&root)
            .expect_err("staging root itself must not be accepted for cleanup");

        assert!(
            err.contains("basename must start"),
            "unexpected validation error: {err}"
        );
    }

    #[test]
    fn chroot_cleanup_authorizer_rejects_outside_staging_root() {
        let outside = tempfile::Builder::new()
            .prefix(SANDBOX_CHROOT_ENTRY_PREFIX)
            .tempdir()
            .expect("create outside chroot-looking dir");

        let err = authorize_chroot_cleanup_path(outside.path())
            .expect_err("sandbox-looking dirs outside AH staging roots must be rejected");

        assert!(
            err.contains("must be under"),
            "unexpected validation error: {err}"
        );
    }

    #[tokio::test]
    async fn active_sessions_tracks_only_authorized_chroot_cleanup_paths() {
        let safe = sandbox_chroot_tempdir();
        let unsafe_dir = tempfile::Builder::new()
            .prefix(SANDBOX_CHROOT_ENTRY_PREFIX)
            .tempdir()
            .expect("create unsafe chroot-looking dir");
        let active_sessions = ActiveSessions::new();

        active_sessions.register(100, Some(safe.path().join("."))).await;
        active_sessions.register(101, Some(unsafe_dir.path().to_path_buf())).await;

        let chroot_paths = active_sessions.chroot_paths.lock().await;
        assert_eq!(chroot_paths.len(), 1);
        assert_eq!(
            chroot_paths.get(&100),
            Some(&safe.path().canonicalize().unwrap())
        );
        assert!(
            !chroot_paths.contains_key(&101),
            "unsafe chroot cleanup path must not be tracked"
        );
    }

    /// `DaemonServer::new` must not create the listener socket with
    /// permissions that allow "other" (non owner/group) users to
    /// connect. A world-writable socket combined with the macOS
    /// LaunchDaemon (root) would mean any local user could exercise
    /// the privileged trampoline.
    #[tokio::test]
    async fn socket_is_not_world_accessible() {
        let dir = tempdir().expect("tempdir");
        let socket_path = dir.path().join("ah-fs-snapshots-daemon.sock");
        let state = Arc::new(DaemonState::new(
            "info".to_string(),
            false,
            dir.path().to_path_buf(),
            vec![],
            vec![],
        ));
        let server = DaemonServer::new(socket_path.clone(), state).expect("create server");
        // We only need the file metadata; let the server drop without
        // serving anything.
        let meta = std::fs::metadata(&socket_path).expect("socket metadata");
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o007,
            0,
            "socket {:?} must not be readable/writable by 'other' (mode = {:#o})",
            socket_path,
            mode
        );
        // Defense in depth: also make sure we did not regress to the
        // historical 0o666 default that exposed the trampoline.
        assert_ne!(
            mode, 0o666,
            "socket must not be world-writable (regression of 0o666 default)"
        );
        drop(server);
    }

    /// A root daemon started from a user's runtime directory must hand the
    /// socket pathname to that runtime-dir owner; otherwise unprivileged `ah`
    /// clients get `EACCES` even though the daemon is running. This assertion
    /// also covers the non-root test process case, where the ownership already
    /// matches and the helper is a no-op.
    #[tokio::test]
    async fn socket_owner_matches_runtime_directory_owner() {
        let dir = tempdir().expect("tempdir");
        let socket_path = dir.path().join("ah-fs-snapshots-daemon.sock");
        let state = Arc::new(DaemonState::new(
            "info".to_string(),
            false,
            dir.path().to_path_buf(),
            vec![],
            vec![],
        ));
        let server = DaemonServer::new(socket_path.clone(), state).expect("create server");

        let dir_meta = std::fs::metadata(dir.path()).expect("runtime dir metadata");
        let socket_meta = std::fs::symlink_metadata(&socket_path).expect("socket metadata");
        assert_eq!(
            (socket_meta.uid(), socket_meta.gid()),
            (dir_meta.uid(), dir_meta.gid()),
            "socket should be owned by its runtime directory owner"
        );
        drop(server);
    }

    /// The socket ownership helper must never follow a symlink planted at the
    /// socket path. `lchown_socket_path` first verifies the path itself is a
    /// Unix socket via `symlink_metadata`, so a symlink is rejected before any
    /// ownership change is attempted.
    #[test]
    fn socket_lchown_rejects_symlink_paths() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("target-file");
        let link = dir.path().join("socket-link");
        std::fs::write(&target, "not a socket").expect("write target");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let error = lchown_socket_path(&link, unsafe { libc::geteuid() }, unsafe {
            libc::getegid()
        })
        .expect_err("symlink path must not be accepted as a socket");

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    fn state_with_allowlist(
        zfs: Vec<String>,
        btrfs: Vec<String>,
        unrestricted: bool,
    ) -> DaemonState {
        DaemonState::new_any_build(
            "info".to_string(),
            false,
            std::env::temp_dir(),
            zfs,
            btrfs,
            unrestricted,
        )
    }

    #[tokio::test]
    async fn legacy_zfs_mutation_selectors_fail_closed() {
        let log_path = write_zfs_security_test_log(
            "legacy-zfs-mutation-selectors-fail-closed",
            "Legacy selectors remain decodable but must never reach privileged ZFS mutation.\n",
        );
        let _failure_log = FailureLog(log_path.clone());
        let state = state_with_allowlist(vec![], vec![], true);
        let requests = [
            Request::clone_zfs("pool/work@snap".to_string(), "pool/work-clone".to_string()),
            Request::snapshot_zfs("pool/work".to_string(), "pool/work@snap".to_string()),
            Request::delete_zfs("pool/work".to_string()),
            Request::set_mountpoint_zfs(
                "pool/work".to_string(),
                "/tmp/ah-zfs-clones/work".to_string(),
            ),
            Request::unmount_zfs("pool/work".to_string()),
        ];

        for (index, request) in requests.into_iter().enumerate() {
            let response = state
                .process_request(
                    request,
                    format!("legacy-zfs-{index}"),
                    Vec::new(),
                    ActiveSessions::new(),
                    None,
                )
                .await;
            let Response::Error(message) = response else {
                panic!(
                    "legacy mutation selector {index} did not fail closed; log={}",
                    log_path.display()
                );
            };
            let message = String::from_utf8_lossy(&message);
            assert!(
                message.contains("legacy unowned ZFS mutation request is disabled"),
                "unexpected denial for selector {index}: {message}; log={}",
                log_path.display()
            );
        }
    }

    #[tokio::test]
    async fn exact_zfs_dispatch_rejects_malformed_authority_before_substrate_access() {
        use crate::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsExactResourcePolicy, ZfsLeaseRenewalRequest,
            ZfsResourceIdentity,
        };

        let log_path = write_zfs_security_test_log(
            "exact-zfs-dispatch-rejects-malformed-authority-before-substrate-access",
            "dispatcher must route exact selectors and reject malformed authority without invoking zfs\n",
        );
        let _failure_log = FailureLog(log_path.clone());
        let state = state_with_allowlist(vec!["pool/work".to_string()], vec![], false);
        let malformed = ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: Vec::new(),
            lease_id: b"zfs-workspace:branch-a".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let requests = vec![
            Request::delete_zfs_exact("pool/work-clone".to_string(), malformed.clone()),
            Request::unmount_zfs_exact("pool/work-clone".to_string(), malformed.clone()),
            Request::confirm_zfs_absent_exact("pool/work-clone".to_string(), malformed),
            Request::RenewZfsLease(ZfsLeaseRenewalRequest {
                targets: vec![b"pool/work-clone".to_vec()],
                identity: ZfsResourceIdentity {
                    owner: b"ah-local".to_vec(),
                    branch: Vec::new(),
                    lease_id: b"zfs-workspace:branch-a".to_vec(),
                    lease_expires_epoch: 4_000_000_000,
                    lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
                },
            }),
        ];

        for (index, request) in requests.into_iter().enumerate() {
            let response = state
                .process_request(
                    request,
                    format!("exact-zfs-malformed-{index}"),
                    Vec::new(),
                    ActiveSessions::new(),
                    None,
                )
                .await;
            let Response::Error(message) = response else {
                panic!(
                    "malformed exact selector {index} was accepted; log={}",
                    log_path.display()
                );
            };
            let message = String::from_utf8_lossy(&message);
            assert!(
                message.contains("invalid ZFS AH branch"),
                "unexpected exact-selector rejection {index}: {message}; log={}",
                log_path.display()
            );
            use std::io::Write as _;
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&log_path)
                    .expect("open dispatcher test log"),
                "selector={index} response={message}"
            )
            .expect("append dispatcher result");
        }
    }

    #[tokio::test]
    async fn exact_zfs_dispatch_rejects_non_utf8_targets_before_substrate_access() {
        use crate::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsExactResourcePolicy, ZfsLeaseRenewalRequest,
            ZfsResourceIdentity,
        };

        let log_path = write_zfs_security_test_log(
            "exact-zfs-dispatch-rejects-non-utf8-targets",
            "new privileged selectors reject malformed target bytes before path or substrate access\n",
        );
        let _failure_log = FailureLog(log_path.clone());
        let state = state_with_allowlist(vec!["pool/work".to_string()], vec![], false);
        let policy = ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: b"branch-a".to_vec(),
            lease_id: b"zfs-workspace:branch-a".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch-a".to_vec(),
            lease_id: b"zfs-workspace:branch-a".to_vec(),
            lease_expires_epoch: 4_000_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let requests = vec![
            Request::DeleteZfsExact((vec![0xff], policy.clone())),
            Request::UnmountZfsExact((vec![0xff], policy.clone())),
            Request::ConfirmZfsAbsentExact((vec![0xff], policy)),
            Request::RenewZfsLease(ZfsLeaseRenewalRequest {
                targets: vec![vec![0xff]],
                identity: identity.clone(),
            }),
            Request::SnapshotZfsOwned((
                vec![0xff],
                b"pool/work@snapshot".to_vec(),
                identity.clone(),
            )),
            Request::SnapshotZfsOwned((b"pool/work".to_vec(), vec![0xff], identity.clone())),
            Request::CreateZfsOwned((vec![0xff], identity.clone())),
            Request::CloneZfsOwned((vec![0xff], b"pool/work-clone".to_vec(), identity.clone())),
            Request::CloneZfsOwned((b"pool/work@snapshot".to_vec(), vec![0xff], identity.clone())),
            Request::DeleteZfsOwned((
                vec![0xff],
                crate::types::ZfsResourcePolicy {
                    owner: identity.owner.clone(),
                    lifecycle: identity.lifecycle.clone(),
                },
            )),
            Request::UnmountZfsOwned((
                vec![0xff],
                crate::types::ZfsResourcePolicy {
                    owner: identity.owner,
                    lifecycle: identity.lifecycle,
                },
            )),
        ];
        for (index, request) in requests.into_iter().enumerate() {
            let response = state
                .process_request(
                    request,
                    format!("exact-zfs-non-utf8-{index}"),
                    Vec::new(),
                    ActiveSessions::new(),
                    None,
                )
                .await;
            let Response::Error(message) = response else {
                panic!(
                    "non-UTF-8 selector {index} was accepted; log={}",
                    log_path.display()
                );
            };
            assert!(
                String::from_utf8_lossy(&message).contains("UTF-8"),
                "unexpected non-UTF-8 rejection; log={}",
                log_path.display()
            );
            use std::io::Write as _;
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&log_path)
                    .expect("open dispatcher test log"),
                "selector={index} response={}",
                String::from_utf8_lossy(&message)
            )
            .expect("append dispatcher result");
        }
    }

    #[tokio::test]
    async fn zfs_dispatch_serializes_renewal_against_exact_delete() {
        use crate::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsExactResourcePolicy, ZfsResourceIdentity,
        };
        use std::os::unix::fs::PermissionsExt as _;

        struct EnvGuard {
            key: &'static str,
            previous: Option<std::ffi::OsString>,
        }

        impl EnvGuard {
            fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
                let previous = std::env::var_os(key);
                unsafe { std::env::set_var(key, value) };
                Self { key, previous }
            }
        }

        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.previous.take() {
                    Some(value) => unsafe { std::env::set_var(self.key, value) },
                    None => unsafe { std::env::remove_var(self.key) },
                }
            }
        }

        /// Quote a path for a POSIX `sh` script that is generated, written to
        /// disk and then executed by the code under test.
        fn sh_quote(path: &std::path::Path) -> String {
            let mut quoted = String::from("'");
            for character in path.to_string_lossy().chars() {
                if character == '\'' {
                    quoted.push_str("'\\''");
                } else {
                    quoted.push(character);
                }
            }
            quoted.push('\'');
            quoted
        }

        let _env_guard = crate::operations::ZFS_TEST_ENV_LOCK.lock().await;
        let temp = tempfile::tempdir().expect("create fake ZFS directory");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake ZFS bin directory");
        let fake_zfs = fake_bin.join("zfs");
        let marker = temp.path().join("renewal-started");
        // Created by the test once it has issued the racing exact delete and
        // observed that the fence held. Until it exists, the fake `zfs set`
        // blocks, so the daemon's ZFS mutation lock is provably still held.
        let release = temp.path().join("renewal-release");
        let log_path = write_zfs_security_test_log(
            "zfs-dispatch-serializes-renewal-against-exact-delete",
            "production dispatcher must not enter exact deletion while substrate renewal is active\n",
        );
        // Absolute, so the transcript the fake writes does not depend on the
        // child inheriting the test's working directory, and so the path this
        // test prints on failure can be opened without knowing that directory.
        let log_path = std::fs::canonicalize(&log_path).unwrap_or(log_path);
        let _failure_log = FailureLog(log_path.clone());
        // The transcript and marker locations are baked into the script rather
        // than passed through the environment. `PATH` still has to travel that
        // way — it is the only channel the production resolver reads — but the
        // two data paths do not, and coupling them to it made a delivery
        // failure indistinguishable from a dispatch failure: both produce a
        // transcript of exactly the header's length and no marker.
        std::fs::write(
            &fake_zfs,
            format!(
                r#"#!/bin/sh
ah_log={log}
ah_marker={marker}
ah_release={release}
printf 'zfs' >> "$ah_log"
for arg in "$@"; do printf '\t%s' "$arg" >> "$ah_log"; done
printf '\n' >> "$ah_log"
if [ "$1" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch-race\tlocal\n'
  printf 'ah:lease-id\tzfs-workspace:branch-race\tlocal\n'
  printf 'ah:lease-expires\t4000000000\tlocal\n'
  printf 'ah:lifecycle\tephemeral-workspace\tlocal\n'
  exit 0
fi
if [ "$1" = "set" ]; then
  printf 'renewal-start\n' >> "$ah_log"
  : > "$ah_marker"
  # Hold the renewal inside its substrate mutation until the test releases it.
  # This used to be `sleep 1`, which made the test's own fence observation a
  # race against a wall clock: the test had to notice the marker, spawn the
  # exact delete and sample it, all within whatever was left of that second.
  # Losing the race did not merely flake -- it turned the ordering assertions
  # into no-ops, because a renewal that had already returned trivially
  # "precedes" the delete. Blocking on an explicit release file removes the
  # clock from the security property entirely.
  #
  # The bound is fail-closed, not a fallback: if the release never arrives the
  # fake exits non-zero, the renewal reports an error, and the test fails
  # loudly on the renewal assertion instead of passing vacuously.
  waited=0
  while [ ! -e "$ah_release" ]; do
    if [ "$waited" -ge 300 ]; then
      printf 'renewal-release-timeout\n' >> "$ah_log"
      exit 90
    fi
    sleep 0.1
    waited=$((waited + 1))
  done
  printf 'renewal-end\n' >> "$ah_log"
  exit 0
fi
if [ "$1" = "list" ]; then
  printf '%s\n' "${{6:-${{5:-${{2:-pool/work-ah_branch_branch-race}}}}}}"
  exit 0
fi
if [ "$1" = "destroy" ]; then exit 0; fi
exit 99
"#,
                log = sh_quote(&log_path),
                marker = sh_quote(&marker),
                release = sh_quote(&release),
            ),
        )
        .expect("write fake ZFS executable");
        let mut permissions =
            std::fs::metadata(&fake_zfs).expect("fake ZFS metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fake_zfs, permissions).expect("make fake ZFS executable");

        let previous_path = std::env::var_os("PATH");
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(previous_path.unwrap_or_default());
        let _path_guard = EnvGuard::set("PATH", path);

        let state = Arc::new(state_with_allowlist(
            vec!["pool/work".to_string()],
            vec![],
            false,
        ));
        let target = "pool/work-ah_branch_branch-race".to_string();
        let identity = ZfsResourceIdentity {
            owner: b"ah-local".to_vec(),
            branch: b"branch-race".to_vec(),
            lease_id: b"zfs-workspace:branch-race".to_vec(),
            lease_expires_epoch: 4_000_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let renewal_state = Arc::clone(&state);
        let renewal_target = target.clone();
        let renewal = tokio::spawn(async move {
            renewal_state
                .process_request(
                    Request::renew_zfs_lease(vec![renewal_target], identity.clone()),
                    "zfs-renewal-race".to_string(),
                    Vec::new(),
                    ActiveSessions::new(),
                    // Root: the fence, not the creator-uid rule, is under test.
                    Some(PeerCred::new(0, 0)),
                )
                .await
        });

        // Liveness only. Reaching the substrate mutation costs three child
        // processes -- `zfs get` twice from identity validation, then `zfs set`
        // -- each a `fork`/`exec` of `/bin/sh` on a runner that is compiling the
        // workspace and running the rest of the catalog at the same time.
        //
        // The previous bound was 2 s, and it was measurably too small: the
        // macOS lane failed here while the renewal went on to return
        // `Success([])`, and `handle_zfs_renew_lease` reaches its only
        // `Response::success()` (operations.rs) solely by falling out of the
        // `zfs set` loop -- so the fake's `set` branch had run and had created
        // this marker, after the sampling window closed. Nothing about the
        // property under test depends on how long that takes; with the release
        // handshake above, the renewal waits for the test rather than the other
        // way round, so this bound may be generous without becoming lenient.
        const MARKER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
        const MARKER_POLL_ATTEMPTS: u32 = 3_000; // 30 s
        for _ in 0..MARKER_POLL_ATTEMPTS {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(MARKER_POLL_INTERVAL).await;
        }
        if !marker.exists() {
            // The renewal's own `Response` is by far the most diagnostic value
            // in this test, and it used to be thrown away: the assertion fired
            // while the task was still in flight, so a failure could say only
            // that the substrate mutation was not reached, never why. Collect
            // it under a bound — a genuinely wedged renewal still fails the
            // test rather than hanging it — and record it alongside the state
            // of the fake tool, so the transcript distinguishes "the
            // dispatcher refused the request" from "the fake was never
            // reachable".
            // Unblock the fake before collecting the outcome. On this path the
            // test is already failing; leaving an `sh` parked in the release
            // wait would only add an orphan and hide the renewal's real result
            // behind a timeout that this branch itself caused.
            let _ = std::fs::write(&release, b"release\n");
            let outcome =
                match tokio::time::timeout(std::time::Duration::from_secs(5), renewal).await {
                    Ok(Ok(Response::Error(message))) => {
                        format!(
                            "renewal returned Error({})",
                            String::from_utf8_lossy(&message)
                        )
                    }
                    Ok(Ok(response)) => format!("renewal returned {response:?}"),
                    Ok(Err(error)) => format!("renewal task panicked or was cancelled: {error}"),
                    Err(_) => "renewal was still running 5s after the marker deadline".to_string(),
                };
            let diagnostics = format!(
                "{outcome}\nfake_zfs={} present={}\nmarker={} present={}\n",
                fake_zfs.display(),
                fake_zfs.exists(),
                marker.display(),
                marker.exists(),
            );
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&log_path) {
                let _ = file.write_all(diagnostics.as_bytes());
            }
            // The log file lives on the runner and is never uploaded, so the
            // discriminator has to travel in the panic message itself: a
            // `Success` response with the marker present after the join means
            // the renewal did reach `zfs set` and this deadline simply closed
            // first, which is a different defect from the fake being
            // unreachable. That distinction was invisible in CI before.
            panic!(
                "renewal never reached its substrate mutation within {:?}; {outcome}; \
                 marker_present_after_join={}; fake_zfs_present={}; log={} ({} bytes)",
                MARKER_POLL_INTERVAL * MARKER_POLL_ATTEMPTS,
                marker.exists(),
                fake_zfs.exists(),
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0),
            );
        }

        let delete_state = Arc::clone(&state);
        let delete_target = target.clone();
        let policy = ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: b"branch-race".to_vec(),
            lease_id: b"zfs-workspace:branch-race".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let delete = tokio::spawn(async move {
            delete_state
                .process_request(
                    Request::delete_zfs_exact(delete_target, policy),
                    "zfs-delete-race".to_string(),
                    Vec::new(),
                    ActiveSessions::new(),
                    Some(PeerCred::new(0, 0)),
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !delete.is_finished(),
            "exact deletion bypassed the in-flight renewal fence; log={}",
            log_path.display()
        );
        assert!(
            !std::fs::read_to_string(&log_path)
                .expect("read in-flight ZFS log")
                .contains("zfs\tdestroy\t"),
            "exact deletion mutated ZFS before renewal completed; log={}",
            log_path.display()
        );

        // Both fence observations above were made while the renewal was
        // provably still inside `zfs set`, because the fake blocks there until
        // this file appears. Release it only now, so neither assertion could
        // have been satisfied by a renewal that had already finished.
        std::fs::write(&release, b"release\n").expect("release the in-flight renewal");

        assert!(
            matches!(renewal.await.expect("join renewal"), Response::Success(_)),
            "renewal failed; log={}",
            log_path.display()
        );
        assert!(
            matches!(delete.await.expect("join deletion"), Response::Success(_)),
            "exact deletion failed after renewal; log={}",
            log_path.display()
        );
        let log = std::fs::read_to_string(&log_path).expect("read final ZFS log");
        let renewal_end = log.find("renewal-end").expect("renewal end in log");
        let destroy = log.find("zfs\tdestroy\t").expect("exact destroy in log");
        assert!(
            renewal_end < destroy,
            "exact deletion entered before renewal completed:\n{log}\nlog={}",
            log_path.display()
        );
    }

    /// `..` traversal that previously slipped through the lexical
    /// `starts_with` check must be rejected, even though it lexically
    /// "starts with" the allowed prefix after the `/allowed/` segment.
    #[test]
    fn btrfs_parent_traversal_is_rejected() {
        let state = state_with_allowlist(vec![], vec!["/allowed".to_string()], false);
        let err = state
            .validate_btrfs_path("/allowed/../etc")
            .expect_err("traversal must be rejected");
        assert!(err.contains("'..'"), "error should mention '..': {err}");

        // The deeper escape the audit called out must also fail.
        assert!(state.validate_btrfs_path("/allowed/../../etc").is_err());
    }

    /// A legitimate in-allowlist btrfs path passes.
    #[test]
    fn btrfs_in_allowlist_path_passes() {
        let dir = tempdir().expect("tempdir");
        let allowed = dir.path().join("subvol");
        std::fs::create_dir_all(&allowed).unwrap();
        let child = allowed.join("snap1");
        let state =
            state_with_allowlist(vec![], vec![allowed.to_string_lossy().into_owned()], false);
        assert!(state.validate_btrfs_path(allowed.to_str().unwrap()).is_ok());
        assert!(state.validate_btrfs_path(child.to_str().unwrap()).is_ok());
    }

    /// A ZFS dataset name containing a `..` component is rejected.
    #[test]
    fn zfs_parent_traversal_dataset_is_rejected() {
        let state = state_with_allowlist(vec!["pool/ok".to_string()], vec![], false);
        assert!(state.validate_zfs_dataset("pool/ok/../../rpool").is_err());
        assert!(state.validate_zfs_dataset("../rpool").is_err());
        // Absolute and illegal-charset names are rejected too.
        assert!(state.validate_zfs_dataset("/rpool").is_err());
        assert!(state.validate_zfs_dataset("pool/ok;rm").is_err());
    }

    /// A legitimate in-allowlist ZFS dataset (plus snapshot/clone
    /// suffixes) passes.
    #[test]
    fn zfs_in_allowlist_dataset_passes() {
        let state = state_with_allowlist(vec!["pool/ok".to_string()], vec![], false);
        assert!(state.validate_zfs_dataset("pool/ok").is_ok());
        assert!(state.validate_zfs_dataset("pool/ok@snap1").is_ok());
        assert!(state.validate_zfs_dataset("pool/ok/child").is_ok());
        assert!(state.validate_zfs_dataset("pool/ok-ah_clone_42").is_ok());
    }

    /// The out-of-allowlist denial messages must not tell an operator that
    /// dropping every flag disables restrictions. That advice was true only
    /// under the old default-open behaviour; the validators now fail closed,
    /// so following it leaves the daemon rejecting everything and points the
    /// reader at `--unrestricted` as the apparent remedy. Assert the accurate
    /// guidance instead, for both the ZFS and Btrfs messages.
    #[test]
    fn restriction_denials_do_not_advise_removing_the_allowlist() {
        let log = write_zfs_security_test_log(
            "restriction-denial-guidance",
            "verifies out-of-allowlist denials describe fail-closed behaviour accurately\n",
        );
        // Match the crate convention: on panic the guard prints the log path
        // and its size so a failing run points at the artifact directly.
        let _failure_log = FailureLog(log.clone());
        let state = state_with_allowlist(
            vec!["pool/ok".to_string()],
            vec!["/srv/ok".to_string()],
            false,
        );

        let zfs = state.validate_zfs_dataset("pool/elsewhere").expect_err("expected ZFS denial");
        let btrfs = state.validate_btrfs_path("/srv/elsewhere").expect_err("expected Btrfs denial");

        for (kind, message) in [("ZFS", &zfs), ("Btrfs", &btrfs)] {
            assert!(
                !message.contains("remove all flags to disable restrictions"),
                "{kind} denial still advises removing every flag to disable restrictions; \
                 the validators fail closed. message={message:?}; log={}",
                log.display()
            );
            assert!(
                message.contains("fails CLOSED"),
                "{kind} denial does not state that an empty allowlist fails closed; \
                 message={message:?}; log={}",
                log.display()
            );
            // The real default-open switches are the build's (`DaemonBuild`):
            // a dev-test build has two, a production build none, and a
            // production denial must not send its operator to a switch the
            // daemon refuses (`dev_mode_denials_name_only_the_switches_the_build_has`
            // covers both wordings in either build).
            match DaemonBuild::CURRENT {
                DaemonBuild::DevTest => assert!(
                    message.contains("--unrestricted") && message.contains("AH_DEV_MODE=1"),
                    "{kind} denial does not name the two real default-open switches; \
                     message={message:?}; log={}",
                    log.display()
                ),
                DaemonBuild::Production => assert!(
                    message.contains("no default-open mode") && !message.contains("AH_DEV_MODE=1"),
                    "{kind} denial of a production build names a default-open switch it \
                     does not have; message={message:?}; log={}",
                    log.display()
                ),
            }
        }
    }

    #[test]
    fn zfs_owned_create_requires_strict_allowlisted_child() {
        let log = write_zfs_security_test_log(
            "owned-create-strict-child",
            "verifies filesystem allocation cannot reuse snapshot/clone allowlist suffixes\n",
        );
        let state = state_with_allowlist(vec!["pool/ok".to_string()], vec![], false);
        assert!(
            state.validate_zfs_child_dataset("pool/ok/child").is_ok(),
            "strict child was rejected; log={}",
            log.display()
        );
        for target in [
            "pool/ok",
            "pool/ok@snapshot",
            "pool/ok-ah_clone_42",
            "pool/outside/child",
        ] {
            assert!(
                state.validate_zfs_child_dataset(target).is_err(),
                "non-child create target {target:?} was accepted; log={}",
                log.display()
            );
        }
    }

    /// In non-dev / non-unrestricted mode with no allowlist, the daemon
    /// fails CLOSED: every operation is rejected.
    #[test]
    fn no_allowlist_non_unrestricted_fails_closed() {
        let state = state_with_allowlist(vec![], vec![], false);
        assert!(state.validate_btrfs_path("/anything").is_err());
        assert!(state.validate_zfs_dataset("pool/anything").is_err());
    }

    /// The explicit `--unrestricted` opt-in restores default-open.
    #[test]
    fn unrestricted_opt_in_allows_without_allowlist() {
        let state = state_with_allowlist(vec![], vec![], true);
        assert!(state.validate_btrfs_path("/anything").is_ok());
        assert!(state.validate_zfs_dataset("pool/anything").is_ok());
        // But a malformed name is still rejected even when unrestricted.
        assert!(state.validate_zfs_dataset("pool/../etc").is_err());
        assert!(state.validate_btrfs_path("/x/../etc").is_err());
    }

    fn write_zfs_security_test_log(test_name: &str, details: &str) -> std::path::PathBuf {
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

    /// Captures the attacker scenario where a peer authorized to talk to the
    /// privileged daemon (e.g. via the per-user socket ACL) requests
    /// `SetMountpointZfs` with a mountpoint that targets a sensitive
    /// host-controlled directory. Mounting a peer-writable ZFS clone over
    /// `/etc/sudoers.d`, `/root`, `/boot`, or `/` would let the peer shadow
    /// root-owned configuration with content they fully control. The
    /// authorizer must reject every such mountpoint regardless of whether
    /// the dataset name itself passed the allowlist check.
    #[test]
    fn zfs_mountpoint_rejects_arbitrary_host_paths() {
        let log_path = write_zfs_security_test_log(
            "zfs-mountpoint-rejects-arbitrary-host-paths",
            "verifies SetMountpointZfs authorizer refuses attacker-supplied mountpoints \
             outside the configured staging roots\n",
        );

        let roots = vec![PathBuf::from("/tmp/ah-zfs-clones")];
        std::fs::create_dir_all(&roots[0]).ok();

        for malicious in [
            "/etc/sudoers.d",
            "/etc/cron.d",
            "/root",
            "/boot",
            "/usr/local/bin",
            "/",
            "/tmp/ah-zfs-clones/../etc",
            "/tmp/../etc/cron.d",
            "relative/path",
            "",
        ] {
            let result = authorize_zfs_mountpoint_against_roots(malicious, &roots);
            assert!(
                result.is_err(),
                "attacker mountpoint must be refused but was accepted: {malicious:?}; log={}",
                log_path.display()
            );
        }

        // Sanity check: a path strictly under the staging root is allowed.
        let legit = format!("/tmp/ah-zfs-clones/legit_{}", std::process::id());
        assert!(
            authorize_zfs_mountpoint_against_roots(&legit, &roots).is_ok(),
            "legitimate staging-root mountpoint must be accepted; log={}",
            log_path.display()
        );

        // Defense in depth: the staging root itself must not be accepted as a
        // mountpoint (only strict descendants) so a peer cannot replace the
        // staging directory wholesale.
        let root_self = roots[0].to_string_lossy().into_owned();
        assert!(
            authorize_zfs_mountpoint_against_roots(&root_self, &roots).is_err(),
            "the staging root itself must not be accepted as a mountpoint; log={}",
            log_path.display()
        );
    }

    /// Symlinks planted inside the staging root must not be able to escape
    /// the prefix check. The authorizer canonicalizes before the prefix test,
    /// so a symlink under `/tmp/ah-zfs-clones` that points at `/etc` resolves
    /// outside the allowlist and is refused.
    #[test]
    fn zfs_mountpoint_rejects_symlink_escape() {
        let log_path = write_zfs_security_test_log(
            "zfs-mountpoint-rejects-symlink-escape",
            "verifies SetMountpointZfs authorizer canonicalizes the candidate path \
             so symlinks cannot widen the staging-root boundary\n",
        );

        let temp_root = tempdir().expect("tempdir for staging root");
        let staging_root = temp_root.path().join("ah-zfs-clones");
        std::fs::create_dir_all(&staging_root).expect("create staging root");
        let escape_target = temp_root.path().join("outside-root");
        std::fs::create_dir_all(&escape_target).expect("create escape target");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&escape_target, staging_root.join("escape"))
            .expect("plant escape symlink");

        let candidate = staging_root.join("escape").join("hostile-mount");
        let roots = vec![staging_root.clone()];

        let err = authorize_zfs_mountpoint_against_roots(
            candidate.to_str().expect("utf8 candidate"),
            &roots,
        )
        .expect_err("symlinked escape must be rejected");
        assert!(
            err.contains("staging root")
                || err.contains("must be a path strictly under")
                || err.contains("under one of"),
            "unexpected rejection reason: {err}; log={}",
            log_path.display()
        );
    }

    // ---------------------------------------------------------------------
    // Identity-naming mount requests (issue
    // 2026-12-01-the-snapshot-daemon-runs-fuse-and-interpose-hosts-as-
    // whatever-uid-the-request-names). A member of the daemon's access group
    // must not obtain a FUSE host or an interpose daemon running as root or
    // as another user by naming that identity in the request. The peer
    // credentials below are fabricated: they stand in for what SO_PEERCRED
    // would report for an unprivileged attacker, which a test process cannot
    // otherwise impersonate. The daemon under test is the real dispatcher,
    // so a refusal here is the refusal a socket client gets.
    // ---------------------------------------------------------------------

    /// The unprivileged peer of the identity-naming dispatch tests. Its uid is
    /// deliberately neither 0 nor the test process's own uid, so a request
    /// naming uid 0 or another uid is a foreign identity for it.
    const ATTACKER_UID: u32 = 4242;
    const ATTACKER_GID: u32 = 4242;
    const VICTIM_UID: u32 = 4343;

    fn attacker_peer() -> Option<PeerCred> {
        Some(PeerCred::new(ATTACKER_UID, ATTACKER_GID))
    }

    /// The identities an unprivileged peer must not be able to name:
    /// root, another user, and its own uid paired with a group it does not
    /// hold (root's group).
    fn foreign_identities() -> [(u32, u32, &'static str); 3] {
        [
            (0, 0, "uid 0 (root)"),
            (VICTIM_UID, ATTACKER_GID, "another user's uid"),
            (
                ATTACKER_UID,
                0,
                "own uid with a group the peer does not hold",
            ),
        ]
    }

    fn expect_identity_refusal(response: Response, what: &str, log_path: &Path) {
        let Response::Error(message) = response else {
            panic!(
                "{what}: an unprivileged peer naming a foreign identity was not refused; log={}",
                log_path.display()
            );
        };
        let message = String::from_utf8_lossy(&message);
        assert!(
            message.contains("refused") && message.contains("peer uid"),
            "{what}: the request failed, but not because the identity was refused \
             (it reached the mount machinery): {message}; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn fuse_mount_refuses_identity_the_peer_does_not_hold() {
        let log_path = write_zfs_security_test_log(
            "fuse-mount-refuses-foreign-identity",
            "MountAgentHarborFsFuse from an unprivileged peer naming uid 0, another uid, or a \
             foreign gid must be refused before any runtime state is created or host spawned.\n",
        );
        let _failure_log = FailureLog(log_path.clone());
        let temp = tempdir().expect("tempdir for FUSE mount points");
        let state = state_with_allowlist(vec![], vec![], true);

        for (index, (uid, gid, what)) in foreign_identities().into_iter().enumerate() {
            let mount_point = temp.path().join(format!("mnt-{index}"));
            let lower = temp.path().join(format!("lower-{index}"));
            std::fs::create_dir_all(&lower).expect("create lower layer");
            let request = AgentHarborFsFuseMountRequest {
                mount_point: mount_point.to_string_lossy().into_owned().into_bytes(),
                uid,
                gid,
                allow_other: false,
                allow_root: false,
                auto_unmount: true,
                writeback_cache: false,
                mount_timeout_ms: 500,
                backstore: crate::types::AgentHarborFsFuseBackstore::Overlay(
                    crate::types::AgentHarborFsHostFsBackstore {
                        root: lower.to_string_lossy().into_owned().into_bytes(),
                        prefer_native_snapshots: false,
                    },
                ),
                materialization_mode: Default::default(),
            };
            let response = state
                .process_request(
                    Request::MountAgentHarborFsFuse(request),
                    format!("fuse-foreign-identity-{index}"),
                    Vec::new(),
                    ActiveSessions::new(),
                    attacker_peer(),
                )
                .await;
            expect_identity_refusal(response, &format!("FUSE mount naming {what}"), &log_path);
            assert!(
                !mount_point.exists(),
                "FUSE mount naming {what}: the refused request still created the mount point; \
                 log={}",
                log_path.display()
            );

            // Nothing was registered, and so nothing spawned, for the refusal.
            assert!(
                !state.fuse_manager().has_live_mount().await,
                "FUSE mount naming {what}: a refused request left a registered host; log={}",
                log_path.display()
            );
        }
    }

    #[tokio::test]
    async fn interpose_mount_refuses_identity_the_peer_does_not_hold() {
        let log_path = write_zfs_security_test_log(
            "interpose-mount-refuses-foreign-identity",
            "MountAgentHarborFsInterpose[WithHints] from an unprivileged peer naming uid 0, \
             another uid, or a foreign gid must be refused before any runtime state is \
             created or daemon spawned.\n",
        );
        let _failure_log = FailureLog(log_path.clone());
        let temp = tempdir().expect("tempdir for interpose runtime");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create repo root");
        let state = state_with_allowlist(vec![], vec![], true);

        for (index, (uid, gid, what)) in foreign_identities().into_iter().enumerate() {
            let runtime_dir = temp.path().join(format!("runtime-{index}"));
            let socket_path = temp.path().join(format!("sock-{index}")).join("ahfs.sock");
            let request = AgentHarborFsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid,
                gid,
                mount_timeout_ms: 500,
            };
            let hints = AgentHarborFsInterposeMountHints {
                socket_path: socket_path.to_string_lossy().into_owned().into_bytes(),
                runtime_dir: runtime_dir.to_string_lossy().into_owned().into_bytes(),
            };
            for (variant, request) in [
                (
                    "MountAgentHarborFsInterposeWithHints",
                    Request::MountAgentHarborFsInterposeWithHints((request.clone(), hints)),
                ),
                (
                    "MountAgentHarborFsInterpose",
                    Request::MountAgentHarborFsInterpose(request),
                ),
            ] {
                let response = state
                    .process_request(
                        request,
                        format!("interpose-foreign-identity-{index}"),
                        Vec::new(),
                        ActiveSessions::new(),
                        attacker_peer(),
                    )
                    .await;
                expect_identity_refusal(response, &format!("{variant} naming {what}"), &log_path);
            }
            assert!(
                !runtime_dir.exists() && !socket_path.parent().expect("socket parent").exists(),
                "interpose mount naming {what}: the refused request still created its runtime \
                 directory; log={}",
                log_path.display()
            );
        }
        assert!(
            !state.interpose_manager().has_live_session().await,
            "a refused interpose request left a live session; log={}",
            log_path.display()
        );
    }
}

/// A denied dataset is explained to whoever runs the daemon. The production
/// wording must point at the service configuration, never at the repository's
/// test filesystems and scripts, which a system-service operator does not have.
#[cfg(test)]
mod allowlist_guidance_tests {
    use super::{AllowlistKind, allowlist_guidance};

    #[test]
    fn production_guidance_names_the_service_configuration() {
        for (kind, option, flag) in [
            (
                AllowlistKind::Zfs,
                "snapshotDaemon.allowedZfsDatasets",
                "--allowed-zfs-dataset",
            ),
            (
                AllowlistKind::Btrfs,
                "snapshotDaemon.allowedBtrfsPaths",
                "--allowed-btrfs-path",
            ),
        ] {
            let production = allowlist_guidance(kind, false);
            assert!(production.contains(option), "{production}");
            assert!(production.contains(flag), "{production}");
            assert!(
                production.contains("ah-fs-snapshots-daemon.service"),
                "{production}"
            );
            for dev_only in [
                "create-test-filesystems",
                "start-ah-fs-snapshots-daemon.sh",
                "test",
            ] {
                assert!(
                    !production.contains(dev_only),
                    "production guidance must not mention {dev_only:?}: {production}"
                );
            }

            let dev = allowlist_guidance(kind, true);
            assert!(dev.contains("just create-test-filesystems"), "{dev}");
            assert!(
                dev.contains("scripts/start-ah-fs-snapshots-daemon.sh"),
                "{dev}"
            );
        }
    }
}

/// Idle exit (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon
/// Replacement").
///
/// No mocks: each test binds a real Unix socket and runs the real accept
/// loop, with a duplicate of the listening descriptor standing in for the one
/// systemd keeps. Live work is created through the same registries the
/// request handlers use (`ActiveSessions`, the decision-token table), because
/// starting a real sandbox child or FUSE host needs root and a kernel module.
#[cfg(all(test, unix))]
mod idle_exit_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, OwnedFd};

    const IDLE: Duration = Duration::from_millis(200);
    /// Comfortably longer than the idle period plus one check interval.
    const PATIENCE: Duration = Duration::from_secs(3);

    fn test_state(log_directory: &Path) -> Arc<DaemonState> {
        Arc::new(DaemonState::new_any_build(
            "info".to_string(),
            false,
            log_directory.to_path_buf(),
            vec![],
            vec![],
            true,
        ))
    }

    /// Bind a socket the way systemd does and return a socket-activated
    /// server on it, plus a duplicate of the listening descriptor that keeps
    /// the socket (and its backlog) alive after the server drops its own.
    fn socket_activated(dir: &Path, state: Arc<DaemonState>) -> (DaemonServer, PathBuf, OwnedFd) {
        let socket_path = dir.join("daemon.sock");
        let std_listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind test socket");
        let kept = std_listener.as_fd().try_clone_to_owned().expect("duplicate listener fd");
        std_listener.set_nonblocking(true).expect("nonblocking listener");
        let listener = UnixListener::from_std(std_listener).expect("tokio listener");
        let server = DaemonServer::from_listener(listener, socket_path.clone(), state)
            .with_idle_exit_after(Some(IDLE));
        (server, socket_path, kept)
    }

    /// One request over the daemon's wire format: a big-endian u32 length,
    /// then the SSZ-encoded request; the response is framed the same way.
    fn ping_blocking(socket: &Path, io_timeout: Duration) -> Result<Response> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(io_timeout))?;
        stream.set_write_timeout(Some(io_timeout))?;
        let request = encode_ssz(&Request::ping());
        stream.write_all(&(request.len() as u32).to_be_bytes())?;
        stream.write_all(&request)?;
        let mut len = [0_u8; 4];
        stream.read_exact(&mut len)?;
        let mut response = vec![0_u8; u32::from_be_bytes(len) as usize];
        stream.read_exact(&mut response)?;
        decode_ssz(&response)
    }

    fn reopen(kept: &OwnedFd) -> UnixListener {
        let fd = kept.try_clone().expect("duplicate kept fd");
        let std_listener = std::os::unix::net::UnixListener::from(fd);
        std_listener.set_nonblocking(true).expect("nonblocking listener");
        UnixListener::from_std(std_listener).expect("tokio listener")
    }

    #[tokio::test]
    async fn exits_cleanly_after_the_idle_period() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut server, _socket, _kept) = socket_activated(temp.path(), test_state(temp.path()));

        let result = timeout(PATIENCE, server.run()).await;
        assert!(
            matches!(result, Ok(Ok(()))),
            "an idle socket-activated daemon did not exit: {result:?}"
        );
        assert!(
            server.exited_idle(),
            "run returned without recording an idle exit"
        );
        server.shutdown().await.expect("shutdown after idle exit");
    }

    #[tokio::test]
    async fn stays_up_while_a_client_connection_is_open() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut server, socket, _kept) = socket_activated(temp.path(), test_state(temp.path()));
        // Connected but silent: its handler stays alive until EOF.
        let _client = std::os::unix::net::UnixStream::connect(&socket).expect("connect");

        let result = timeout(PATIENCE, server.run()).await;
        assert!(
            result.is_err(),
            "the daemon exited with a client connected: {result:?}"
        );
        assert!(!server.exited_idle());
    }

    #[tokio::test]
    async fn stays_up_while_a_spawned_child_is_registered() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut server, _socket, _kept) = socket_activated(temp.path(), test_state(temp.path()));
        server.active_sessions.register(std::process::id(), None).await;

        let result = timeout(PATIENCE, server.run()).await;
        assert!(
            result.is_err(),
            "the daemon exited with a live child: {result:?}"
        );
        assert!(!server.exited_idle());
    }

    #[tokio::test]
    async fn stays_up_while_a_decision_token_is_unconsumed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = test_state(temp.path());
        state.decision_tokens.register(
            b"token".to_vec(),
            ElevationCapability {
                canonical_command: b"true".to_vec(),
                run_as_uid: 0,
                run_as_gid: 0,
                registered_by_uid: 0,
            },
        );
        let (mut server, _socket, _kept) = socket_activated(temp.path(), state);

        let result = timeout(PATIENCE, server.run()).await;
        assert!(
            result.is_err(),
            "the daemon exited with an unconsumed token: {result:?}"
        );
        assert!(!server.exited_idle());
    }

    #[tokio::test]
    async fn a_connection_queued_during_exit_is_served_by_the_next_instance() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut first, socket, kept) = socket_activated(temp.path(), test_state(temp.path()));
        timeout(PATIENCE, first.run())
            .await
            .expect("first instance exits")
            .expect("first run");
        assert!(first.exited_idle());
        first.shutdown().await.expect("first shutdown");

        // Nothing is accepting now. The connection must still succeed and
        // wait in the backlog of the socket the service manager holds.
        let client_socket = socket.clone();
        let ping = tokio::task::spawn_blocking(move || ping_blocking(&client_socket, PATIENCE));
        tokio::time::sleep(IDLE).await;

        // The service manager starts the next instance on the same socket.
        let mut second =
            DaemonServer::from_listener(reopen(&kept), socket.clone(), test_state(temp.path()));
        let serving = tokio::spawn(async move {
            let _ = timeout(PATIENCE, second.run()).await;
        });
        let response = timeout(PATIENCE, ping)
            .await
            .expect("queued ping answered in time")
            .expect("ping task")
            .expect("ping response");
        assert!(
            matches!(response, Response::Success(_)),
            "queued ping got {response:?}"
        );
        serving.abort();
    }

    #[tokio::test]
    async fn a_self_bound_daemon_ignores_the_idle_period() {
        let temp = tempfile::tempdir().expect("tempdir");
        let server = DaemonServer::new(temp.path().join("self.sock"), test_state(temp.path()))
            .expect("self-bound server")
            .with_idle_exit_after(Some(IDLE));
        assert_eq!(server.idle_exit_after, None);
    }
}

/// Idle re-exec at the server level (specs/Daemon-Hot-Upgrades.md, "Under
/// OpenRC: idle re-exec"): with a replacement requested, `run` returns, and
/// hands back its listener, only once the idle predicate holds. Real
/// sockets, real child registration and real tokens; no stand-ins.
#[cfg(all(test, target_os = "linux"))]
mod idle_reexec_tests {
    use super::*;
    use crate::replacement::ReplacementRequest;
    use std::io::{Read, Write};

    const PATIENCE: Duration = Duration::from_secs(5);
    /// How long the live work lasts in the cases below.
    const WORK: Duration = Duration::from_millis(1500);

    fn test_state(log_directory: &Path) -> Arc<DaemonState> {
        Arc::new(DaemonState::new_any_build(
            "info".to_string(),
            false,
            log_directory.to_path_buf(),
            vec![],
            vec![],
            true,
        ))
    }

    fn self_bound(
        dir: &Path,
        state: Arc<DaemonState>,
    ) -> (DaemonServer, PathBuf, ReplacementRequest) {
        let socket = dir.join("daemon.sock");
        let request = ReplacementRequest::new();
        let server = DaemonServer::new(socket.clone(), state)
            .expect("self-bound server")
            .with_replacement(Some(request.clone()));
        (server, socket, request)
    }

    fn ping_blocking(socket: &Path) -> Result<Response> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let request = encode_ssz(&Request::ping());
        stream.write_all(&(request.len() as u32).to_be_bytes())?;
        stream.write_all(&request)?;
        let mut len = [0_u8; 4];
        stream.read_exact(&mut len)?;
        let mut response = vec![0_u8; u32::from_be_bytes(len) as usize];
        stream.read_exact(&mut response)?;
        decode_ssz(&response)
    }

    /// Run the server with a replacement requested while `work` holds live
    /// work for [`WORK`], then ends it with `end`. The server must return
    /// for the replacement, and only after the work ended.
    async fn assert_waits_for(
        mut server: DaemonServer,
        request: ReplacementRequest,
        end: impl FnOnce(),
    ) {
        request.request();
        let ended_at = std::sync::Mutex::new(None);
        let (result, ()) = tokio::join!(timeout(PATIENCE, server.run()), async {
            tokio::time::sleep(WORK).await;
            end();
            *ended_at.lock().unwrap() = Some(Instant::now());
        });
        let returned_at = Instant::now();
        assert!(
            matches!(result, Ok(Ok(()))),
            "run did not return for the replacement: {result:?}"
        );
        let ended_at = ended_at.lock().unwrap().expect("the work was ended");
        assert!(returned_at >= ended_at, "replaced while live work existed");
        assert!(
            server.take_replacement_listener().is_some(),
            "run returned without handing back the listener"
        );
        assert!(!server.exited_idle(), "a replacement is not an idle exit");
    }

    #[tokio::test]
    async fn replacement_waits_for_open_client() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (server, socket, request) = self_bound(temp.path(), test_state(temp.path()));
        let client = std::os::unix::net::UnixStream::connect(&socket).expect("connect");
        assert_waits_for(server, request, move || drop(client)).await;
    }

    #[tokio::test]
    async fn replacement_waits_for_registered_child() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (server, _socket, request) = self_bound(temp.path(), test_state(temp.path()));
        let sessions = server.active_sessions.clone();
        sessions.register(std::process::id(), None).await;
        let handle = tokio::runtime::Handle::current();
        assert_waits_for(server, request, move || {
            // `end` runs inside the join on this runtime; unregister on a
            // blocking-free path by spawning and not awaiting the handle.
            handle.spawn(async move { sessions.unregister(std::process::id()).await });
        })
        .await;
    }

    #[tokio::test]
    async fn replacement_waits_for_unconsumed_token() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = test_state(temp.path());
        state.decision_tokens.register(
            b"token".to_vec(),
            ElevationCapability {
                canonical_command: b"true".to_vec(),
                run_as_uid: 0,
                run_as_gid: 0,
                registered_by_uid: 0,
            },
        );
        let (server, _socket, request) = self_bound(temp.path(), state.clone());
        assert_waits_for(server, request, move || {
            let _ = state.decision_tokens.validate_and_consume(b"token", b"true", 0, 0);
        })
        .await;
    }

    /// The Deadline rule at the server: a request a registered child holds
    /// past a 1 s deadline is overdue (state file and report), the server
    /// keeps running on the old image, and it still replaces once the child
    /// is gone.
    #[tokio::test]
    async fn held_past_the_deadline_is_overdue_and_still_replaces_once_idle() {
        use crate::replacement::{ReplacementReporter, ReplacementState, ReplacementStatus};
        let temp = tempfile::tempdir().expect("tempdir");
        let status_path = temp.path().join("replacement-status.json");
        let (server, _socket, request) = self_bound(temp.path(), test_state(temp.path()));
        let mut server = server.with_replacement_reporter(ReplacementReporter::new(
            Duration::from_secs(1),
            Some(status_path.clone()),
            None,
        ));
        let sessions = server.active_sessions.clone();
        sessions.register(std::process::id(), None).await;
        request.request();

        let observed = std::sync::Mutex::new(Vec::new());
        let (result, ()) = tokio::join!(timeout(PATIENCE, server.run()), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            observed
                .lock()
                .unwrap()
                .push(ReplacementStatus::read(&status_path).expect("read"));
            tokio::time::sleep(Duration::from_millis(2000)).await;
            observed
                .lock()
                .unwrap()
                .push(ReplacementStatus::read(&status_path).expect("read"));
            sessions.unregister(std::process::id()).await;
        });
        assert!(
            matches!(result, Ok(Ok(()))),
            "run did not return for the replacement once idle: {result:?}"
        );
        let observed = observed.into_inner().unwrap();
        let states: Vec<_> = observed.iter().map(|s| s.as_ref().map(|s| s.state)).collect();
        assert_eq!(
            states,
            [
                Some(ReplacementState::Pending),
                Some(ReplacementState::Overdue)
            ],
            "{observed:?}"
        );
        let overdue = observed[1].as_ref().unwrap();
        assert_eq!(overdue.deadline_secs, 1);
        assert!(overdue.waited_secs >= 1, "{overdue:?}");
        assert_eq!(
            overdue.live_work,
            [crate::replacement::LiveWork::new(
                "sandbox or elevated child process",
                1
            )]
        );
        assert_eq!(server.replacement_reporter.overdue_reports(), 1);
        assert!(server.take_replacement_listener().is_some());
    }

    #[tokio::test]
    async fn no_replacement_without_request() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut server, _socket, _request) = self_bound(temp.path(), test_state(temp.path()));
        let result = timeout(Duration::from_secs(3), server.run()).await;
        assert!(
            result.is_err(),
            "run returned with no replacement requested: {result:?}"
        );
    }

    #[tokio::test]
    async fn replacement_returns_the_listener_and_the_next_image_serves_its_backlog() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut first, socket, request) = self_bound(temp.path(), test_state(temp.path()));
        request.request();
        timeout(PATIENCE, first.run())
            .await
            .expect("the idle server replaces at once")
            .expect("run");
        let listener = first.take_replacement_listener().expect("listener handed back");

        // Nothing accepts now. A connection must still succeed and wait in
        // the backlog of the listener, which stays open, as across execve.
        let client_socket = socket.clone();
        let ping = tokio::task::spawn_blocking(move || ping_blocking(&client_socket));
        tokio::time::sleep(Duration::from_millis(300)).await;

        listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(listener).expect("tokio listener");
        let mut second =
            DaemonServer::from_reexec_listener(listener, socket.clone(), test_state(temp.path()));
        assert_eq!(second.listener_origin(), ListenerOrigin::Reexec);
        let serving = tokio::spawn(async move {
            let _ = timeout(PATIENCE, second.run()).await;
        });
        let response = timeout(PATIENCE, ping)
            .await
            .expect("queued ping answered in time")
            .expect("ping task")
            .expect("ping response");
        assert!(
            matches!(response, Response::Success(_)),
            "queued ping got {response:?}"
        );
        serving.abort();
    }

    #[tokio::test]
    async fn a_reexec_listener_owns_its_socket_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let socket = temp.path().join("daemon.sock");
        let std_listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(std_listener).expect("tokio listener");
        let server =
            DaemonServer::from_reexec_listener(listener, socket.clone(), test_state(temp.path()))
                .with_replacement(Some(ReplacementRequest::new()));
        assert!(
            server.replacement_request().is_some(),
            "a re-executed daemon can be replaced again"
        );
        server.shutdown().await.expect("shutdown");
        assert!(
            !socket.exists(),
            "shutdown left the socket of a re-executed daemon"
        );
    }

    #[tokio::test]
    async fn replace_via_ignored_under_socket_activation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let socket = temp.path().join("daemon.sock");
        let std_listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(std_listener).expect("tokio listener");
        let server = DaemonServer::from_listener(listener, socket, test_state(temp.path()))
            .with_replacement(Some(ReplacementRequest::new()));
        assert!(server.replacement_request().is_none());
    }
}

/// The build gate on the default-open switches ([`DaemonBuild`]).
///
/// Every decision takes the build as a parameter, so both builds are tested
/// whichever one this test binary is (`cargo test` with or without
/// `--features dev-test-daemon`). Only the `dev_mode_this_build_*` tests read
/// the feature this binary was compiled with, so they are the ones that turn
/// red when the `cfg` gate in [`DaemonBuild::CURRENT`] is removed. The
/// process-level proof (exit status, a served request) is
/// `tests/dev_mode_build_gate.rs`. Every name contains `dev_mode`, the filter
/// of the acceptance runs.
#[cfg(all(test, unix))]
mod daemon_build_gate_tests {
    use super::*;
    use std::io::Write as _;

    /// One unique log per test, holding every case it checked. On a panic it
    /// prints its path and size, as the other tests of this crate do.
    struct CaseLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl CaseLog {
        fn new(test: &str) -> Self {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots-daemon");
            std::fs::create_dir_all(&dir).expect("create test log directory");
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time before epoch")
                .as_nanos();
            let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
            let file = std::fs::File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, line: impl std::fmt::Display) {
            writeln!(self.file, "{line}").expect("write test log");
        }
    }

    impl Drop for CaseLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// Sockets of a daemon one user started: Linux per-user, a dev build's
    /// per-worktree socket, and macOS per-user.
    fn per_user_sockets() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/run/user/1000/agentharborfsd/ah-fs-snapshots-daemon"),
            PathBuf::from("/run/user/1000/agentharborfsd/checkout-0123abcd/ah-fs-snapshots-daemon"),
            PathBuf::from("/Users/dev/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon"),
        ]
    }

    /// The system-wide socket every user reaches, in each spelling.
    fn system_wide_sockets() -> Vec<PathBuf> {
        vec![
            Path::new(ah_domain_types::LINUX_SYSTEM_SOCKET_DIR).join("ah-fs-snapshots-daemon"),
            Path::new(ah_domain_types::workspace::MACOS_SYSTEM_SOCKET_DIR)
                .join("ah-fs-snapshots-daemon"),
            // On macOS `/var` is a symlink to `/private/var`: a daemon given
            // the resolved spelling serves the same system-wide socket.
            Path::new("/private/var/run/agent-harbor").join("ah-fs-snapshots-daemon"),
        ]
    }

    fn all_sockets() -> Vec<PathBuf> {
        per_user_sockets().into_iter().chain(system_wide_sockets()).collect()
    }

    /// `AH_DEV_MODE` opens a dev-test daemon by default only behind a
    /// per-user socket. A `release` build in dev mode resolves the
    /// system-wide socket (or a root daemon binds it), and serving every user
    /// default-open there would lift the dataset restrictions machine-wide
    /// (`issues/2026-11-04-a-release-daemon-started-from-a-dev-shell-uses-the-per-user-fs-snapshots-socket-for-its-whole-life.org`).
    /// A production build is never opened by it (the next test).
    #[test]
    fn dev_mode_default_open_never_applies_to_a_system_wide_socket() {
        let mut log = CaseLog::new("dev_mode_default_open_never_applies_to_a_system_wide_socket");
        for socket in per_user_sockets() {
            log.record(format_args!("dev-test per-user {socket:?}"));
            assert!(
                dev_mode_default_open_for(DaemonBuild::DevTest, true, &socket),
                "{socket:?}"
            );
            assert!(
                !dev_mode_default_open_for(DaemonBuild::DevTest, false, &socket),
                "{socket:?}"
            );
        }
        for socket in system_wide_sockets() {
            log.record(format_args!("dev-test system-wide {socket:?}"));
            assert!(
                !dev_mode_default_open_for(DaemonBuild::DevTest, true, &socket),
                "{socket:?}"
            );
            assert!(
                !dev_mode_default_open_for(DaemonBuild::DevTest, false, &socket),
                "{socket:?}"
            );
        }
    }

    /// A production build reads `AH_DEV_MODE` as unset: on a per-user or
    /// per-worktree socket as much as on the system-wide one, dev mode does
    /// not open its validators.
    #[test]
    fn dev_mode_never_opens_the_validators_of_a_production_build() {
        let mut log = CaseLog::new("dev_mode_never_opens_the_validators_of_a_production_build");
        for socket in all_sockets() {
            for dev_mode in [true, false] {
                let decision =
                    startup_default_open_in(DaemonBuild::Production, false, dev_mode, &socket);
                log.record(format_args!("{socket:?} dev_mode={dev_mode}: {decision:?}"));
                assert!(
                    !dev_mode_default_open_for(DaemonBuild::Production, dev_mode, &socket),
                    "AH_DEV_MODE={dev_mode} opened a production build on {socket:?}; log={}",
                    log.path.display()
                );
                assert_eq!(
                    decision,
                    Ok(false),
                    "production build on {socket:?}, AH_DEV_MODE={dev_mode}; log={}",
                    log.path.display()
                );
            }
        }
    }

    /// A production build refuses to start with `--unrestricted`, on every
    /// socket and in dev mode or not, and says why and what to do instead.
    /// The euid is not an input of the decision, so the refusal is the same
    /// for root and for anyone else.
    #[test]
    fn dev_mode_production_build_refuses_unrestricted() {
        let mut log = CaseLog::new("dev_mode_production_build_refuses_unrestricted");
        for socket in all_sockets() {
            for dev_mode in [true, false] {
                let decision =
                    startup_default_open_in(DaemonBuild::Production, true, dev_mode, &socket);
                log.record(format_args!("{socket:?} dev_mode={dev_mode}: {decision:?}"));
                let refusal = match decision {
                    Err(refusal) => refusal,
                    Ok(open) => panic!(
                        "a production build accepted --unrestricted (default-open={open}) on \
                         {socket:?}, AH_DEV_MODE={dev_mode}; log={}",
                        log.path.display()
                    ),
                };
                for needed in [
                    "--unrestricted is refused",
                    "production build",
                    "--allowed-zfs-dataset",
                    "dev-test-daemon",
                ] {
                    assert!(
                        refusal.contains(needed),
                        "the refusal does not say {needed:?}: {refusal:?}; log={}",
                        log.path.display()
                    );
                }
            }
        }
    }

    /// The control: a dev-test build keeps the dev behaviour. An explicit
    /// `--unrestricted` opens any socket, and `AH_DEV_MODE` opens a per-user
    /// socket but never the system-wide one.
    #[test]
    fn dev_mode_dev_test_build_keeps_both_switches() {
        let mut log = CaseLog::new("dev_mode_dev_test_build_keeps_both_switches");
        for socket in all_sockets() {
            for dev_mode in [true, false] {
                let decision =
                    startup_default_open_in(DaemonBuild::DevTest, true, dev_mode, &socket);
                log.record(format_args!(
                    "--unrestricted {socket:?} dev_mode={dev_mode}: {decision:?}"
                ));
                assert_eq!(decision, Ok(true), "{socket:?}; log={}", log.path.display());
            }
            let decision = startup_default_open_in(DaemonBuild::DevTest, false, false, &socket);
            log.record(format_args!("neither {socket:?}: {decision:?}"));
            assert_eq!(
                decision,
                Ok(false),
                "{socket:?}; log={}",
                log.path.display()
            );
        }
        for socket in per_user_sockets() {
            let decision = startup_default_open_in(DaemonBuild::DevTest, false, true, &socket);
            log.record(format_args!(
                "AH_DEV_MODE per-user {socket:?}: {decision:?}"
            ));
            assert_eq!(decision, Ok(true), "{socket:?}; log={}", log.path.display());
        }
        for socket in system_wide_sockets() {
            let decision = startup_default_open_in(DaemonBuild::DevTest, false, true, &socket);
            log.record(format_args!(
                "AH_DEV_MODE system-wide {socket:?}: {decision:?}"
            ));
            assert_eq!(
                decision,
                Ok(false),
                "{socket:?}; log={}",
                log.path.display()
            );
        }
    }

    /// The default build is a production build: the decision `main` takes
    /// refuses `--unrestricted`, and dev mode opens nothing.
    #[cfg(not(feature = "dev-test-daemon"))]
    #[test]
    fn dev_mode_this_build_is_production_without_the_feature() {
        let mut log = CaseLog::new("dev_mode_this_build_is_production_without_the_feature");
        log.record(format_args!("CURRENT={:?}", DaemonBuild::CURRENT));
        assert_eq!(
            DaemonBuild::CURRENT,
            DaemonBuild::Production,
            "log={}",
            log.path.display()
        );
        assert_eq!(DaemonBuild::CURRENT.as_str(), "production");
        for socket in all_sockets() {
            let refused = startup_default_open(true, false, &socket);
            let dev_mode = startup_default_open(false, true, &socket);
            log.record(format_args!(
                "{socket:?}: --unrestricted {refused:?}; AH_DEV_MODE {dev_mode:?}"
            ));
            assert!(refused.is_err(), "{socket:?}; log={}", log.path.display());
            assert_eq!(
                dev_mode,
                Ok(false),
                "{socket:?}; log={}",
                log.path.display()
            );
        }
    }

    /// The control of the previous test: with the feature, the decision
    /// `main` takes is the dev behaviour, unchanged.
    #[cfg(feature = "dev-test-daemon")]
    #[test]
    fn dev_mode_this_build_is_dev_test_with_the_feature() {
        let mut log = CaseLog::new("dev_mode_this_build_is_dev_test_with_the_feature");
        log.record(format_args!("CURRENT={:?}", DaemonBuild::CURRENT));
        assert_eq!(
            DaemonBuild::CURRENT,
            DaemonBuild::DevTest,
            "log={}",
            log.path.display()
        );
        assert_eq!(DaemonBuild::CURRENT.as_str(), "dev-test");
        for socket in per_user_sockets() {
            let unrestricted = startup_default_open(true, false, &socket);
            let dev_mode = startup_default_open(false, true, &socket);
            log.record(format_args!(
                "{socket:?}: --unrestricted {unrestricted:?}; AH_DEV_MODE {dev_mode:?}"
            ));
            assert_eq!(
                unrestricted,
                Ok(true),
                "{socket:?}; log={}",
                log.path.display()
            );
            assert_eq!(dev_mode, Ok(true), "{socket:?}; log={}", log.path.display());
        }
    }

    /// A release-channel build never carries the switches: the predicate of
    /// the compile-time assertion next to [`DaemonBuild`].
    #[test]
    fn dev_mode_switches_are_refused_in_a_release_channel_build() {
        let mut log = CaseLog::new("dev_mode_switches_are_refused_in_a_release_channel_build");
        for (build, channel, allowed) in [
            (
                DaemonBuild::DevTest,
                ah_domain_types::BuildChannel::Release,
                false,
            ),
            (
                DaemonBuild::DevTest,
                ah_domain_types::BuildChannel::Dev,
                true,
            ),
            (
                DaemonBuild::Production,
                ah_domain_types::BuildChannel::Release,
                true,
            ),
            (
                DaemonBuild::Production,
                ah_domain_types::BuildChannel::Dev,
                true,
            ),
        ] {
            log.record(format_args!("{build:?} in {channel:?}: allowed={allowed}"));
            assert_eq!(
                build_allowed_in_channel(build, channel),
                allowed,
                "{build:?} in {channel:?}; log={}",
                log.path.display()
            );
        }
    }

    /// A denial names only the default-open switches its build has: a
    /// production operator is never sent to `--unrestricted` or
    /// `AH_DEV_MODE=1`, which their daemon refuses or ignores.
    #[test]
    fn dev_mode_denials_name_only_the_switches_the_build_has() {
        let mut log = CaseLog::new("dev_mode_denials_name_only_the_switches_the_build_has");
        for message in [
            removing_flags_guidance(DaemonBuild::Production).to_string(),
            unrestricted_required_msg(DaemonBuild::Production, "ZFS dataset", "pool/x"),
            unrestricted_required_msg(DaemonBuild::Production, "Btrfs path", "/srv/x"),
        ] {
            log.record(format_args!("production: {message}"));
            assert!(
                message.contains("no default-open mode"),
                "{message:?}; log={}",
                log.path.display()
            );
            for misleading in [
                "AH_DEV_MODE=1",
                "pass --unrestricted",
                "opting into default-open",
            ] {
                assert!(
                    !message.contains(misleading),
                    "a production denial says {misleading:?}: {message:?}; log={}",
                    log.path.display()
                );
            }
        }
        let guidance = removing_flags_guidance(DaemonBuild::DevTest);
        log.record(format_args!("dev-test: {guidance}"));
        assert!(
            guidance.contains("--unrestricted") && guidance.contains("AH_DEV_MODE=1"),
            "{guidance:?}; log={}",
            log.path.display()
        );
        let required = unrestricted_required_msg(DaemonBuild::DevTest, "ZFS dataset", "pool/x");
        log.record(format_args!("dev-test: {required}"));
        assert!(
            required.contains("pass --unrestricted"),
            "{required:?}; log={}",
            log.path.display()
        );
    }

    /// A library embedder gets the same gate as the daemon binary: the public
    /// constructor keeps `unrestricted` only in a dev-test build, and in a
    /// production build the state fails closed (`honoured_unrestricted`).
    /// The process-level counterpart is in `tests/dev_mode_build_gate.rs`.
    #[test]
    fn dev_mode_production_state_refuses_unrestricted() {
        let mut log = CaseLog::new("dev_mode_production_state_refuses_unrestricted");
        for (build, requested, honoured) in [
            (DaemonBuild::Production, true, false),
            (DaemonBuild::Production, false, false),
            (DaemonBuild::DevTest, true, true),
            (DaemonBuild::DevTest, false, false),
        ] {
            let actual = honoured_unrestricted(build, requested);
            log.record(format!("{build:?} unrestricted={requested} -> {actual}"));
            assert_eq!(
                actual,
                honoured,
                "{build:?}: unrestricted={requested} must be honoured as {honoured}; log={}",
                log.path.display()
            );
        }

        // This build's public constructor applies the same rule.
        let state = DaemonState::new_with_options(
            "info".to_string(),
            false,
            std::env::temp_dir(),
            vec![],
            vec![],
            true,
        );
        let expected = DaemonBuild::CURRENT.has_default_open_switches();
        log.record(format!(
            "{:?}: new_with_options(unrestricted=true) -> {}",
            DaemonBuild::CURRENT,
            state.unrestricted
        ));
        assert_eq!(
            state.unrestricted,
            expected,
            "{:?}: new_with_options must keep unrestricted only in a dev-test build; log={}",
            DaemonBuild::CURRENT,
            log.path.display()
        );
        let denial = state.validate_zfs_dataset("AH_test_zfs/dev-mode-library-probe");
        log.record(format!("probe -> {denial:?}"));
        assert_eq!(
            denial.is_ok(),
            expected,
            "{:?}: a no-allowlist state must fail closed unless this is a dev-test build: \
             {denial:?}; log={}",
            DaemonBuild::CURRENT,
            log.path.display()
        );
    }
}
