// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A socket only this user may connect to, named by an address a process
//! hands its child in an environment variable: how a recorder serves its PTY
//! child something once, across the hop where portable-pty closes every
//! inherited descriptor above stderr (`close_random_fds`). The launch's
//! secrets ([`crate::launch_secrets`]) and the gate link
//! (`ah_recorder::gate_link`) cross it this way.
//!
//! On Linux the socket is abstract, so nothing is left on disk whatever
//! happens to the process; elsewhere it is in a fresh owner-only directory,
//! removed when the caller drops it.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// The prefix that marks an abstract socket's address.
#[cfg(target_os = "linux")]
const ABSTRACT: &str = "@";

/// Bind a fresh private socket named after `prefix`, and return it, its
/// address (for the environment variable that hands it over), and the
/// directory that holds it where there is one (keep it while the socket is
/// served).
#[cfg(target_os = "linux")]
pub fn bind(prefix: &str) -> io::Result<(UnixListener, PathBuf, Option<tempfile::TempDir>)> {
    use std::io::Read as _;
    use std::os::linux::net::SocketAddrExt;
    let mut name = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut name)?;
    let name: String = name.iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!("{prefix}-{name}");
    let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
    let listener = UnixListener::bind_addr(&address)?;
    Ok((listener, PathBuf::from(format!("{ABSTRACT}{name}")), None))
}

/// Bind a fresh private socket, as on Linux, in an owner-only directory.
#[cfg(not(target_os = "linux"))]
pub fn bind(_prefix: &str) -> io::Result<(UnixListener, PathBuf, Option<tempfile::TempDir>)> {
    // A socket's path is short, and a private $TMPDIR can be long.
    let base = Some(std::env::temp_dir())
        .filter(|dir| dir.as_os_str().len() < 60)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let directory = tempfile::Builder::new().prefix("ahls").tempdir_in(base)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
    let path = directory.path().join("s");
    let listener = UnixListener::bind(&path)?;
    Ok((listener, path, Some(directory)))
}

/// Connect to the socket at `address`, as [`bind`] named it.
pub fn connect(address: &Path) -> io::Result<UnixStream> {
    #[cfg(target_os = "linux")]
    if let Some(name) = address.to_str().and_then(|path| path.strip_prefix(ABSTRACT)) {
        use std::os::linux::net::SocketAddrExt;
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
        return UnixStream::connect_addr(&address);
    }
    UnixStream::connect(address)
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a connected socket and an out-buffer of the size given.
    let answer = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut size,
        )
    };
    (answer == 0).then_some(peer.uid)
}

#[cfg(not(target_os = "linux"))]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: a connected socket and two valid out-pointers.
    (unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

/// Whether the peer of `stream` runs as this user.
pub fn peer_is_this_user(stream: &UnixStream) -> bool {
    // SAFETY: always succeeds.
    peer_uid(stream) == Some(unsafe { libc::geteuid() })
}

/// The pid of the peer of `stream`, as the kernel reports it
/// (`SO_PEERCRED` on Linux, `LOCAL_PEERPID` on macOS); `None` where it cannot.
#[cfg(target_os = "linux")]
pub fn peer_pid(stream: &UnixStream) -> Option<i32> {
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a connected socket and an out-buffer of the size given.
    let answer = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut size,
        )
    };
    (answer == 0 && peer.pid > 0).then_some(peer.pid)
}

/// The pid of the peer of `stream` (`LOCAL_PEERPID`).
#[cfg(target_os = "macos")]
pub fn peer_pid(stream: &UnixStream) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut size = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: a connected socket and an out-buffer of the size given.
    let answer = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut size,
        )
    };
    (answer == 0 && pid > 0).then_some(pid)
}

/// No peer pid on other platforms.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn peer_pid(_stream: &UnixStream) -> Option<i32> {
    None
}

/// The parent of process `pid`; `None` when it is gone or cannot be read.
#[cfg(target_os = "linux")]
pub fn parent_pid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid ...`; `comm` may hold spaces and parentheses.
    let after = stat.get(stat.rfind(')')? + 1..)?;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// The parent of process `pid` (`proc_pidinfo`, `PROC_PIDTBSDINFO`).
#[cfg(target_os = "macos")]
pub fn parent_pid(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: an out-buffer of the size given.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then_some(info.pbi_ppid as i32)
}

/// No parent lookup on other platforms.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn parent_pid(_pid: i32) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connected peer is named by its pid, and a process's parent is read.
    #[test]
    fn a_peer_is_named_by_its_pid_and_its_parent_is_read() {
        let (one, _two) = UnixStream::pair().expect("pair");
        let own = i32::try_from(std::process::id()).expect("pid");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert_eq!(peer_pid(&one), Some(own));
            // SAFETY: getppid cannot fail.
            assert_eq!(parent_pid(own), Some(unsafe { libc::getppid() }));
        }
        let _ = (one, own);
    }

    /// Where the kernel knows no peer, there is no pid and no user: a socket
    /// that was never connected answers `SO_PEERCRED` with pid 0 and uid -1,
    /// and neither is taken for a process or for this user.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_socket_without_a_peer_names_no_pid_and_no_user() {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: creates a descriptor, owned right below.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(fd >= 0, "socket: {}", io::Error::last_os_error());
        // SAFETY: a fresh descriptor that nothing else owns.
        let unconnected = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
        assert_eq!(peer_pid(&unconnected), None);
        assert!(!peer_is_this_user(&unconnected));
    }
}
