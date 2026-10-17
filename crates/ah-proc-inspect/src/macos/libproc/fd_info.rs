// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Descriptor inventory: `proc_pidinfo(PROC_PIDLISTFDS)` and, per
//! descriptor, `proc_pidfdinfo(PROC_PIDFDVNODEPATHINFO | PROC_PIDFDSOCKETINFO
//! | PROC_PIDFDPIPEINFO)`.
//!
//! On macOS the descriptor inventory carries most of what Linux learns from
//! `/proc/<pid>/syscall`: a blocked process with a terminal on stdin, a TCP
//! socket in `SYN_SENT`, or an empty pipe whose write end it holds itself
//! points at what it is waiting for even though the blocking call is
//! invisible.

use serde::{Deserialize, Serialize};

use super::ffi;
use super::socket_info::{MacSocketInfo, socket_info};
use super::{c_pid, clear_errno, errno, map_errno, pidfdinfo_struct};
use crate::error::InspectError;
use crate::types::{FdInfo, FdType};

/// `vnode_info::vi_type`, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VnodeType {
    /// A regular file.
    Regular,
    /// A directory.
    Directory,
    /// A character device (terminals, `/dev/null`, ...).
    CharDevice,
    /// A named pipe.
    Fifo,
    /// Anything else (block device, symlink, socket vnode, ...).
    Other(i32),
}

impl VnodeType {
    fn from_raw(raw: i32) -> Self {
        match raw {
            ffi::VREG => Self::Regular,
            2 => Self::Directory,
            ffi::VCHR => Self::CharDevice,
            ffi::VFIFO => Self::Fifo,
            other => Self::Other(other),
        }
    }
}

/// What one descriptor refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacFdKind {
    /// A file-system object.
    Vnode {
        /// Its path, when the kernel can name it.
        path: Option<String>,
        /// Its type.
        vnode_type: VnodeType,
        /// Whether it is a terminal device.
        is_tty: bool,
    },
    /// A socket.
    Socket(MacSocketInfo),
    /// One end of an anonymous pipe.
    Pipe {
        /// Kernel identity of this end.
        handle: u64,
        /// Kernel identity of the other end (0 once that end is closed).
        peer_handle: u64,
        /// Bytes buffered in the pipe.
        buffered_bytes: u64,
    },
    /// A kqueue.
    Kqueue,
    /// Another kind of descriptor (`PROX_FDTYPE_*`).
    Other(u32),
    /// A descriptor that was listed but could not be described (closed in
    /// between, or refused).
    Unreadable {
        /// Its `PROX_FDTYPE_*`.
        fd_type: u32,
        /// Why.
        reason: String,
    },
}

/// One open descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacFdEntry {
    /// The descriptor number.
    pub fd: u32,
    /// What it refers to.
    pub kind: MacFdKind,
}

impl MacFdEntry {
    /// Whether it is a terminal.
    pub fn is_tty(&self) -> bool {
        matches!(self.kind, MacFdKind::Vnode { is_tty: true, .. })
    }

    /// Whether it is a pipe (anonymous or named).
    pub fn is_pipe(&self) -> bool {
        matches!(
            self.kind,
            MacFdKind::Pipe { .. }
                | MacFdKind::Vnode {
                    vnode_type: VnodeType::Fifo,
                    ..
                }
        )
    }

    /// The socket, if it is one.
    pub fn socket(&self) -> Option<&MacSocketInfo> {
        match &self.kind {
            MacFdKind::Socket(socket) => Some(socket),
            _ => None,
        }
    }

    /// The generic [`FdInfo`].
    pub fn to_fd_info(&self) -> FdInfo {
        match &self.kind {
            MacFdKind::Vnode {
                path,
                vnode_type,
                is_tty,
            } => FdInfo {
                fd: self.fd,
                fd_type: if *is_tty {
                    FdType::Tty
                } else if *vnode_type == VnodeType::Fifo {
                    FdType::Pipe
                } else {
                    FdType::File
                },
                path: path.clone(),
                socket_info: None,
            },
            MacFdKind::Socket(socket) => FdInfo {
                fd: self.fd,
                fd_type: FdType::Socket,
                path: socket.local.clone(),
                socket_info: Some(socket.to_socket_info()),
            },
            MacFdKind::Pipe { handle, .. } => FdInfo {
                fd: self.fd,
                fd_type: FdType::Pipe,
                path: Some(format!("pipe:[{handle:#x}]")),
                socket_info: None,
            },
            MacFdKind::Kqueue | MacFdKind::Other(_) | MacFdKind::Unreadable { .. } => {
                FdInfo::new(self.fd, FdType::Unknown)
            }
        }
    }
}

/// Whether a character device path names a terminal. macOS pseudo-terminal
/// slaves are `/dev/ttys<N>`, the controlling-terminal alias is `/dev/tty`,
/// legacy BSD ptys are `/dev/tty[p-w]<N>` and the console is `/dev/console`.
pub fn is_terminal_path(path: &str) -> bool {
    path.starts_with("/dev/tty") || path == "/dev/console" || path.starts_with("/dev/pts/")
}

fn describe(pid: u32, entry: &libc::proc_fdinfo) -> MacFdKind {
    let fd = entry.proc_fd;
    let fd_type = entry.proc_fdtype;
    let kind = libc::c_int::try_from(fd_type).unwrap_or(-1);
    let unreadable = |error: InspectError| MacFdKind::Unreadable {
        fd_type,
        reason: error.to_string(),
    };
    match kind {
        libc::PROX_FDTYPE_VNODE => {
            // SAFETY: plain data; the flavour fills `vnode_fdinfowithpath`.
            match unsafe {
                pidfdinfo_struct::<ffi::vnode_fdinfowithpath>(
                    pid,
                    fd,
                    ffi::PROC_PIDFDVNODEPATHINFO,
                    "PROC_PIDFDVNODEPATHINFO",
                )
            } {
                Ok(info) => {
                    let path = super::c_chars_to_string(info.pvip.vip_path.as_flattened());
                    let vnode_type = VnodeType::from_raw(info.pvip.vip_vi.vi_type);
                    let is_tty = vnode_type == VnodeType::CharDevice && is_terminal_path(&path);
                    MacFdKind::Vnode {
                        path: (!path.is_empty()).then_some(path),
                        vnode_type,
                        is_tty,
                    }
                }
                Err(error) => unreadable(error),
            }
        }
        libc::PROX_FDTYPE_SOCKET => match socket_info(pid, fd) {
            Ok(socket) => MacFdKind::Socket(socket),
            Err(error) => unreadable(error),
        },
        libc::PROX_FDTYPE_PIPE => {
            // SAFETY: plain data; the flavour fills `pipe_fdinfo`.
            match unsafe {
                pidfdinfo_struct::<ffi::pipe_fdinfo>(
                    pid,
                    fd,
                    ffi::PROC_PIDFDPIPEINFO,
                    "PROC_PIDFDPIPEINFO",
                )
            } {
                Ok(info) => MacFdKind::Pipe {
                    handle: info.pipeinfo.pipe_handle,
                    peer_handle: info.pipeinfo.pipe_peerhandle,
                    buffered_bytes: u64::try_from(info.pipeinfo.pipe_stat.vst_size).unwrap_or(0),
                },
                Err(error) => unreadable(error),
            }
        }
        libc::PROX_FDTYPE_KQUEUE => MacFdKind::Kqueue,
        _ => MacFdKind::Other(fd_type),
    }
}

/// The largest descriptor table [`list_fds`] reads; a bigger one is reported
/// with this many entries.
const MAX_FD_TABLE_ENTRIES: usize = 65_536;

/// The open descriptors of `pid`, at most `max` of them described in detail.
///
/// Returns the described entries (lowest descriptor numbers first) and the
/// total number of open descriptors, so a caller can report truncation. The
/// bound exists because `proc_pidfdinfo` has no timeout
/// (`specs/Agent-Anti-Halting.md` § "macOS: libproc FD Enumeration",
/// `MAX_FDS_TO_INSPECT`).
///
/// # Errors
///
/// As [`super::task_info::task_snapshot`].
pub fn list_fds(pid: u32, max: usize) -> Result<(Vec<MacFdEntry>, usize), InspectError> {
    let cpid = c_pid(pid)?;
    // A NULL buffer asks for the size the table needs right now (XNU answers
    // `(fd_nfiles + 20)` entries). The table can grow before the second call,
    // so the buffer gets headroom, and a completely filled buffer — which may
    // have been truncated — is retried with a larger one, up to a bound.
    clear_errno();
    // SAFETY: a NULL buffer with size 0 is the documented size query.
    let needed =
        unsafe { libc::proc_pidinfo(cpid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Err(map_errno(pid, errno(), "PROC_PIDLISTFDS"));
    }
    let entry_size = std::mem::size_of::<libc::proc_fdinfo>();
    let mut capacity = usize::try_from(needed).unwrap_or(0) / entry_size + 32;
    let mut entries = loop {
        let mut entries: Vec<libc::proc_fdinfo> = vec![
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0,
            };
            capacity
        ];
        let bytes = libc::c_int::try_from(capacity * entry_size)
            .map_err(|_| InspectError::IoError("descriptor table too large".to_string()))?;
        clear_errno();
        // SAFETY: the buffer is valid for `bytes` bytes.
        let written = unsafe {
            libc::proc_pidinfo(
                cpid,
                libc::PROC_PIDLISTFDS,
                0,
                entries.as_mut_ptr().cast(),
                bytes,
            )
        };
        if written < 0 || (written == 0 && errno() != 0) {
            return Err(map_errno(pid, errno(), "PROC_PIDLISTFDS"));
        }
        // 0 with `errno` unset: every descriptor is closed.
        let count = (usize::try_from(written).unwrap_or(0) / entry_size).min(capacity);
        if count < capacity || capacity >= MAX_FD_TABLE_ENTRIES {
            entries.truncate(count);
            break entries;
        }
        capacity = (capacity * 4).min(MAX_FD_TABLE_ENTRIES);
    };
    entries.sort_by_key(|entry| entry.proc_fd);
    let total = entries.len();
    let described = entries
        .iter()
        .take(max)
        .filter_map(|entry| {
            let fd = u32::try_from(entry.proc_fd).ok()?;
            Some(MacFdEntry {
                fd,
                kind: describe(pid, entry),
            })
        })
        .collect();
    Ok((described, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_paths_are_recognised_and_null_is_not() {
        assert!(is_terminal_path("/dev/ttys003"));
        assert!(is_terminal_path("/dev/tty"));
        assert!(is_terminal_path("/dev/console"));
        assert!(!is_terminal_path("/dev/null"));
        assert!(!is_terminal_path("/dev/random"));
    }

    #[test]
    fn a_fifo_vnode_is_a_pipe_and_a_tty_vnode_is_a_tty() {
        let fifo = MacFdEntry {
            fd: 5,
            kind: MacFdKind::Vnode {
                path: Some("/tmp/fifo".into()),
                vnode_type: VnodeType::Fifo,
                is_tty: false,
            },
        };
        assert!(fifo.is_pipe());
        assert_eq!(fifo.to_fd_info().fd_type, FdType::Pipe);
        let tty = MacFdEntry {
            fd: 0,
            kind: MacFdKind::Vnode {
                path: Some("/dev/ttys001".into()),
                vnode_type: VnodeType::CharDevice,
                is_tty: true,
            },
        };
        assert!(tty.is_tty());
        assert_eq!(tty.to_fd_info().fd_type, FdType::Tty);
    }
}
