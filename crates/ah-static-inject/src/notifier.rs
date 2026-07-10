// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H3 — minimal external USER_NOTIF notifier for the hybrid backstop.
//!
//! When the injected shim arms the seccomp backstop with
//! `SECCOMP_FILTER_FLAG_NEW_LISTENER`, `execve`/`execveat` are routed to
//! `SECCOMP_RET_USER_NOTIF`. A rewritten `execve` would reset an in-process
//! `SIGSYS` handler (the SBI-M4a failure), so a *missed* exec must be observed
//! by an EXTERNAL process holding the listener fd. The shim sends that fd out
//! over an AF_UNIX socket via `SCM_RIGHTS`; this helper is the receiving end.
//!
//! Scope (SBI-H3): PROVE the missed exec is observed at the kernel boundary —
//! receive the listener fd, `ioctl(SECCOMP_IOCTL_NOTIF_RECV)` a notification,
//! read its syscall nr (execve == 59), then respond with `CONTINUE` (let the
//! kernel run the original exec) so the traced program makes progress. The full
//! exec REWRITE via the notifier is SBI-H4's concern.
//!
//! x86_64-linux only (the ioctl encodings + `seccomp_notif` layout are
//! platform-specific).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::Path;

/// `_IOC(dir, type, nr, size)` classic ioctl encoding (asm-generic).
const fn ioc(dir: u32, typ: u32, nr: u32, size: u32) -> u64 {
    (((dir) << 30) | ((size) << 16) | ((typ) << 8) | (nr)) as u64
}
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// `SECCOMP_IOCTL_NOTIF_RECV = _IOWR('!', 0, struct seccomp_notif)`.
fn ioctl_notif_recv() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        0,
        std::mem::size_of::<libc::seccomp_notif>() as u32,
    )
}
/// `SECCOMP_IOCTL_NOTIF_SEND = _IOWR('!', 1, struct seccomp_notif_resp)`.
fn ioctl_notif_send() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        1,
        std::mem::size_of::<libc::seccomp_notif_resp>() as u32,
    )
}

/// Response flag: let the kernel actually run the notified syscall (Linux ≥5.5).
const SECCOMP_USER_NOTIF_FLAG_CONTINUE: u32 = 1;

/// A single observed notification: the notified syscall number and the source
/// pid the kernel attributed it to.
#[derive(Debug, Clone, Copy)]
pub struct ObservedNotification {
    /// The notified syscall number (e.g. 59 = `execve`, 322 = `execveat`).
    pub nr: i32,
    /// The kernel-reported source pid of the trapped thread.
    pub pid: u32,
    /// The notification id (used to respond / validate).
    pub id: u64,
}

/// Bind an AF_UNIX listener at `path`, returning the listener. The injected
/// shim connects here to hand over the seccomp listener fd via `SCM_RIGHTS`.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path)
}

/// Accept one connection from the shim and receive the seccomp listener fd it
/// sends via `SCM_RIGHTS` (one accompanying data byte). Returns the received fd.
pub fn receive_listener_fd(listener: &UnixListener) -> io::Result<OwnedFd> {
    let (stream, _addr) = listener.accept()?;
    let sock_fd = {
        use std::os::fd::AsRawFd;
        stream.as_raw_fd()
    };

    let mut data = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // Control buffer for one fd: CMSG_SPACE(sizeof(int)).
    let mut cbuf = [0u8; 64];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr().cast();
    msg.msg_controllen = cbuf.len() as _;

    let n = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    // Walk the control messages for SCM_RIGHTS.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET
                && (*cmsg).cmsg_type == libc::SCM_RIGHTS
            {
                let fd_ptr = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                let fd = std::ptr::read_unaligned(fd_ptr);
                return Ok(OwnedFd::from_raw_fd(fd));
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no SCM_RIGHTS fd in the notifier handoff message",
    ))
}

/// Block on the listener fd until one notification arrives, `RECV` it, and
/// return the observed `(nr, pid, id)`. Does NOT respond — call
/// [`respond_continue`] to release the trapped thread.
pub fn recv_one(listener_fd: RawFd) -> io::Result<ObservedNotification> {
    let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    // NOTIF_RECV blocks until a notification is available.
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_recv() as _,
            std::ptr::addr_of_mut!(notif),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ObservedNotification {
        nr: notif.data.nr,
        pid: notif.pid,
        id: notif.id,
    })
}

/// Respond to a notification with `CONTINUE` — the kernel runs the original
/// syscall (SBI-H3 just observes; the exec REWRITE is H4).
pub fn respond_continue(listener_fd: RawFd, id: u64) -> io::Result<()> {
    let resp = libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: SECCOMP_USER_NOTIF_FLAG_CONTINUE,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_send() as _,
            std::ptr::addr_of!(resp),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
