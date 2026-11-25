// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The kernel-attested identity of a connected client process.
//!
//! The interpose handshake carries the client's pid and ppid, but those are
//! whatever the client chose to send. The daemon confines a connection to the
//! branch its process is bound to, and a process inherits its parent's
//! binding, so both values decide what a caller may reach. They are therefore
//! taken from the kernel (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
//! § Security and Access Control):
//!
//! - the peer pid of the Unix socket: `SO_PEERCRED` on Linux
//!   (<https://man7.org/linux/man-pages/man7/unix.7.html>), `LOCAL_PEERPID` on
//!   macOS (`<sys/un.h>`);
//! - the peer's effective uid and gid, which decide permissions and the
//!   owner of what it creates: `SO_PEERCRED` on Linux, `getpeereid(3)` on
//!   macOS (<https://man.freebsd.org/cgi/man.cgi?query=getpeereid>). The
//!   handshake's uid and gid are not used; a client claiming another
//!   identity would otherwise reach files its own could not;
//! - the parent of a pid: field 4 of `/proc/<pid>/stat` on Linux
//!   (<https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>),
//!   `proc_pidinfo(PROC_PIDTBSDINFO).pbi_ppid` on macOS.
//!
//! Pids are reported in the daemon's pid namespace, which is the namespace in
//! which a launcher names the processes it binds.
//!
//! Windows uses `GetNamedPipeClientProcessId`
//! ([`crate::named_pipe::SyncNamedPipeStream::client_process_id`]).

use std::io;
use std::os::fd::AsRawFd;

/// The kernel's view of the process at the other end of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerProcess {
    /// The peer's process id (thread-group id on Linux).
    pub pid: u32,
    /// The peer's parent process id.
    pub ppid: u32,
    /// The peer's effective user id when it connected.
    pub uid: u32,
    /// The peer's effective group id when it connected.
    pub gid: u32,
}

/// The process at the other end of the Unix socket `stream`, as the kernel
/// reports it.
///
/// Fails when the kernel cannot name the peer in the daemon's pid namespace
/// (it then reports pid 0), or when the parent cannot be read. The caller
/// must refuse such a connection: serving it under a claimed identity is the
/// defect this module exists to close.
pub fn peer_process(stream: &impl AsRawFd) -> io::Result<PeerProcess> {
    let PeerIds { pid, uid, gid } = peer_ids(stream.as_raw_fd())?;
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the kernel does not name the peer process in this pid namespace",
        ));
    }
    let ppid = parent_pid(pid)?;
    Ok(PeerProcess {
        pid,
        ppid,
        uid,
        gid,
    })
}

/// What one query of the socket's peer credentials reports.
struct PeerIds {
    pid: u32,
    uid: u32,
    gid: u32,
}

#[cfg(target_os = "linux")]
fn peer_ids(fd: std::os::fd::RawFd) -> io::Result<PeerIds> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerIds {
        pid: cred.pid as u32,
        uid: cred.uid,
        gid: cred.gid,
    })
}

#[cfg(target_os = "macos")]
fn peer_ids(fd: std::os::fd::RawFd) -> io::Result<PeerIds> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `uid` and `gid` are valid for writes.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerIds {
        pid: pid as u32,
        uid,
        gid,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peer_ids(_fd: std::os::fd::RawFd) -> io::Result<PeerIds> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no kernel peer credentials on this platform",
    ))
}

/// The parent of `pid`, as the kernel reports it.
#[cfg(target_os = "linux")]
pub fn parent_pid(pid: u32) -> io::Result<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_proc_stat_ppid(&stat).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unparsable /proc/{pid}/stat"),
        )
    })
}

/// Field 4 of `/proc/<pid>/stat`. The command name (field 2) is in
/// parentheses and may itself contain spaces and `)`, so the fields are read
/// after its last `)`.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat_ppid(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_ascii_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

/// The parent of `pid`, as the kernel reports it.
#[cfg(target_os = "macos")]
pub fn parent_pid(pid: u32) -> io::Result<u32> {
    // SAFETY: an all-zero `proc_bsdinfo` is a valid value of a plain C struct.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is valid for writes of `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if written != size {
        return Err(io::Error::last_os_error());
    }
    Ok(info.pbi_ppid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn parent_pid(_pid: u32) -> io::Result<u32> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no kernel parent lookup on this platform",
    ))
}

/// Whether `pid` is `ancestor` or one of its descendants, by the kernel's
/// parent links. A process whose chain cannot be read is not a descendant.
pub fn is_self_or_descendant(pid: u32, ancestor: u32) -> bool {
    // Bounded: a pid chain is short, and a racing exit must not loop.
    const MAX_DEPTH: usize = 4096;
    let mut current = pid;
    for _ in 0..MAX_DEPTH {
        if current == ancestor {
            return true;
        }
        if current <= 1 {
            return false;
        }
        match parent_pid(current) {
            Ok(parent) if parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

/// The kernel-attested ancestors of `pid`, nearest first, up to (not
/// including) init. Stops early at a process whose parent cannot be read.
///
/// The daemon binds a process it has not seen to its nearest bound
/// ancestor's branch (`specs/CLI/snapshot.md`, "Branches isolated by process
/// interposition"), also when a process between them never connected, so
/// it walks these links rather than only the parents of processes that
/// registered.
pub fn ancestors(pid: u32) -> Vec<u32> {
    // Bounded: a pid chain is short, and a racing exit must not loop.
    const MAX_DEPTH: usize = 4096;
    let mut out = Vec::new();
    let mut current = pid;
    for _ in 0..MAX_DEPTH {
        match parent_pid(current) {
            Ok(parent) if parent > 1 && parent != current => {
                out.push(parent);
                current = parent;
            }
            _ => break,
        }
    }
    out
}

/// Whether the process `pid` is alive (it exists and is not a zombie
/// waiting to be reaped, as far as `kill(pid, 0)` can tell).
pub fn process_is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn proc_stat_ppid_is_read_after_the_last_parenthesis() {
        assert_eq!(parse_proc_stat_ppid("42 (sh) S 7 42 42 0"), Some(7));
        assert_eq!(parse_proc_stat_ppid("42 (a) b) R 9 1 1"), Some(9));
        assert_eq!(parse_proc_stat_ppid("42 (sh"), None);
    }

    #[test]
    fn the_peer_of_a_socket_pair_is_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let peer = peer_process(&a).unwrap();
        assert_eq!(peer.pid, std::process::id());
        // SAFETY: getppid, geteuid and getegid have no preconditions.
        assert_eq!(peer.ppid, unsafe { libc::getppid() } as u32);
        assert_eq!(peer.uid, unsafe { libc::geteuid() });
        assert_eq!(peer.gid, unsafe { libc::getegid() });
    }

    #[test]
    fn the_ancestors_of_a_child_start_with_this_process() {
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let chain = ancestors(child.id());
        assert_eq!(chain.first(), Some(&std::process::id()));
        // Only the child this test started.
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_child_is_a_descendant_and_its_parent_is_not() {
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let me = std::process::id();
        assert!(is_self_or_descendant(child.id(), me));
        assert!(is_self_or_descendant(me, me));
        assert!(!is_self_or_descendant(me, child.id()));
        // Only the child this test started.
        let _ = child.kill();
        let _ = child.wait();
    }
}
