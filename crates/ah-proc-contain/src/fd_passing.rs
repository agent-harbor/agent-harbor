// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passing open file descriptors between processes over a Unix domain socket
//! (`SCM_RIGHTS`, unix(7) "Ancillary messages",
//! <https://man7.org/linux/man-pages/man7/unix.7.html>).
//!
//! The receiver gets new descriptors for the same open files. The recorder
//! hands a PTY slave to another process with these (`ah_recorder::pty_utils`
//! re-exports them), and the command supervisor receives a recorded launch's
//! piped standard input
//! ([`crate::command_supervisor::StdinHandoff`]). They live here, below both,
//! because `ah-recorder` depends on this crate.

use std::io;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use tracing::debug;

/// Maximum number of file descriptors that can be sent in a single message.
///
/// This is a conservative limit that works across platforms. The actual
/// kernel limit may be higher (typically SCM_MAX_FD or similar).
pub const MAX_FDS_PER_MESSAGE: usize = 16;

/// Send file descriptors over a Unix socket using SCM_RIGHTS.
///
/// This allows passing file descriptors between processes over a Unix domain
/// socket. The receiving process will get new file descriptors that refer to
/// the same underlying kernel objects (files, sockets, PTYs, etc.).
///
/// # Arguments
///
/// * `socket` - The Unix socket to send over (must be a Unix domain socket)
/// * `fds` - Slice of file descriptors to send (max 16)
/// * `data` - Optional data bytes to send alongside the FDs (can be empty)
///
/// # Returns
///
/// The number of data bytes sent.
///
/// # Errors
///
/// Returns an error if:
/// - Too many file descriptors are provided
/// - The socket operation fails
///
/// # Example
///
/// ```no_run
/// use std::os::unix::io::AsRawFd;
/// use std::os::unix::net::UnixStream;
/// use ah_proc_contain::fd_passing::send_fds;
///
/// let (sock_a, sock_b) = UnixStream::pair().unwrap();
/// let file = std::fs::File::open("/dev/null").unwrap();
///
/// // Send the slave FD to another process
/// send_fds(&sock_a, &[file.as_raw_fd()], b"a file").unwrap();
/// ```
pub fn send_fds<S: AsRawFd>(socket: &S, fds: &[RawFd], data: &[u8]) -> io::Result<usize> {
    use std::mem;

    if fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "At least one file descriptor must be provided",
        ));
    }

    if fds.len() > MAX_FDS_PER_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Too many file descriptors ({} > {})",
                fds.len(),
                MAX_FDS_PER_MESSAGE
            ),
        ));
    }

    // We need to send at least one byte of data for the ancillary data to be delivered
    let send_data = if data.is_empty() { &[0u8] } else { data };

    // Calculate the space needed for the control message
    // CMSG_SPACE rounds up to alignment
    let fds_size = mem::size_of_val(fds);
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_size as u32) };

    // Allocate control message buffer with proper alignment
    let mut cmsg_buf = vec![0u8; cmsg_space as usize];

    // Set up the iovec for the data
    let mut iov = libc::iovec {
        iov_base: send_data.as_ptr() as *mut libc::c_void,
        iov_len: send_data.len(),
    };

    // Set up the message header
    // Note: We use mem::zeroed() because musl's msghdr has private padding fields
    // that cannot be set with struct literal syntax.
    // msg_controllen type varies by platform (u32 on macOS/musl, usize on glibc)
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_name = std::ptr::null_mut();
    msg.msg_namelen = 0;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;
    msg.msg_flags = 0;

    // Fill in the control message header
    // SAFETY: We've allocated enough space and properly initialized the buffer
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("Failed to get CMSG_FIRSTHDR"));
        }

        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        // cmsg_len type varies by platform
        (*cmsg).cmsg_len = libc::CMSG_LEN(fds_size as u32) as _;

        // Copy the file descriptors into the control message data area
        let cmsg_data = libc::CMSG_DATA(cmsg);
        std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, cmsg_data, fds_size);

        // Update the control message length to the actual used size
        msg.msg_controllen = libc::CMSG_SPACE(fds_size as u32) as _;
    }

    // Send the message
    let sock_fd = socket.as_raw_fd();
    let ret = unsafe { libc::sendmsg(sock_fd, &msg, 0) };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    debug!(
        fd_count = fds.len(),
        data_len = send_data.len(),
        bytes_sent = ret,
        "Sent file descriptors via SCM_RIGHTS"
    );

    Ok(ret as usize)
}

/// Receive file descriptors from a Unix socket using SCM_RIGHTS.
///
/// This receives file descriptors that were sent by another process via
/// `send_fds`. The returned file descriptors are owned by the calling process
/// and must be closed when no longer needed.
///
/// They are close-on-exec from the moment the kernel installs them
/// (`MSG_CMSG_CLOEXEC`, [`crate::cloexec`], #666), so a child another thread
/// spawns while they are held does not inherit them. A command meant to have
/// one gets it as a standard stream ([`std::process::Stdio::from`], which
/// duplicates it into place in the child) or by clearing the flag in its own
/// child, between `fork` and `exec`.
///
/// # Arguments
///
/// * `socket` - The Unix socket to receive from
/// * `max_fds` - Maximum number of FDs to receive (up to MAX_FDS_PER_MESSAGE)
/// * `data_buf` - Buffer to receive accompanying data (should be at least 1 byte)
///
/// # Returns
///
/// A tuple of (received_fds, data_len) where:
/// - `received_fds` is a Vec of owned file descriptors
/// - `data_len` is the number of data bytes received
///
/// # Errors
///
/// Returns an error if the socket operation fails.
///
/// # Example
///
/// ```no_run
/// use std::os::unix::net::UnixStream;
/// use ah_proc_contain::fd_passing::recv_fds;
///
/// let (sock_a, sock_b) = UnixStream::pair().unwrap();
///
/// // In the receiving process:
/// let mut data_buf = [0u8; 64];
/// let (fds, data_len) = recv_fds(&sock_b, 1, &mut data_buf).unwrap();
/// ```
pub fn recv_fds<S: AsRawFd>(
    socket: &S,
    max_fds: usize,
    data_buf: &mut [u8],
) -> io::Result<(Vec<OwnedFd>, usize)> {
    use std::mem;

    let max_fds = max_fds.min(MAX_FDS_PER_MESSAGE);

    // Ensure we have at least one byte buffer for receiving
    if data_buf.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Data buffer must have at least one byte",
        ));
    }

    // Calculate the space needed for the control message
    let fds_size = max_fds * mem::size_of::<RawFd>();
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_size as u32) };

    // Allocate control message buffer
    let mut cmsg_buf = vec![0u8; cmsg_space as usize];

    // Set up the iovec for receiving data
    let mut iov = libc::iovec {
        iov_base: data_buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: data_buf.len(),
    };

    // Set up the message header
    // Note: We use mem::zeroed() because musl's msghdr has private padding fields
    // that cannot be set with struct literal syntax.
    // msg_controllen type varies by platform (u32 on macOS/musl, usize on glibc)
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_name = std::ptr::null_mut();
    msg.msg_namelen = 0;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;
    msg.msg_flags = 0;

    // Receive the message. The descriptors are installed close-on-exec
    // (`crate::cloexec::RECVMSG_FLAGS`): without the flag they would be
    // inheritable for as long as this process holds them.
    let sock_fd = socket.as_raw_fd();
    let ret = unsafe { libc::recvmsg(sock_fd, &mut msg, crate::cloexec::RECVMSG_FLAGS) };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    let data_len = ret as usize;

    // Extract file descriptors from the control message
    let mut received_fds = Vec::new();

    // SAFETY: We properly initialized the msg structure
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let cmsg_data = libc::CMSG_DATA(cmsg);
                // cmsg_len type varies by platform, cast to usize for arithmetic
                let cmsg_len_base = libc::CMSG_LEN(0) as usize;
                let fd_data_len = ((*cmsg).cmsg_len as usize).saturating_sub(cmsg_len_base);
                let num_fds = fd_data_len / mem::size_of::<RawFd>();

                for i in 0..num_fds {
                    let fd_ptr = (cmsg_data as *const RawFd).add(i);
                    let fd = *fd_ptr;
                    if fd >= 0 {
                        // Take ownership of the received fd
                        received_fds.push(OwnedFd::from_raw_fd(fd));
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    // Where `recvmsg` has no flag for it, each is marked right away; on an
    // error every received descriptor is closed as `received_fds` drops.
    for fd in &received_fds {
        crate::cloexec::after_receive(fd)?;
    }

    debug!(
        fd_count = received_fds.len(),
        data_len, "Received file descriptors via SCM_RIGHTS"
    );

    Ok((received_fds, data_len))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::test_log::{ensure, logged};

    /// #666: a received descriptor is close-on-exec from the moment the kernel
    /// installs it, so a child that another thread spawns while this one holds
    /// it does not inherit it ([`crate::test_inheritance`]). Received without
    /// `MSG_CMSG_CLOEXEC`, it was inheritable for as long as it was held: a
    /// recorded launch's standard input, or a PTY slave, in any child.
    #[test]
    #[serial_test::serial(descriptors)]
    fn a_child_another_thread_spawns_never_holds_a_received_descriptor() {
        logged(
            "a_child_another_thread_spawns_never_holds_a_received_descriptor",
            |log| {
                // What is sent: a pipe the standard library makes close-on-exec
                // atomically, so a child holding its inode holds a received copy.
                let (sent, _writer) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
                let held = crate::test_inheritance::children_holding_what_was_made(log, || {
                    let (from, to) = std::os::unix::net::UnixStream::pair()?;
                    send_fds(&from, &[sent.as_raw_fd()], b"x")?;
                    let mut data = [0u8; 1];
                    let (received, _) = recv_fds(&to, 1, &mut data)?;
                    if received.len() != 1 {
                        return Err(io::Error::other("no descriptor received"));
                    }
                    Ok(received)
                })?;
                ensure!(
                    log,
                    held.is_empty(),
                    "a child another thread spawned held these received pipes (inodes): {held:?}"
                );
                Ok(())
            },
        );
    }
}
