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
/// use ah_recorder::pty_utils::recv_fds;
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

    // Receive the message
    let sock_fd = socket.as_raw_fd();
    let ret = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };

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

    debug!(
        fd_count = received_fds.len(),
        data_len, "Received file descriptors via SCM_RIGHTS"
    );

    Ok((received_fds, data_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{PipeReader, PipeWriter, Write as _};
    use std::os::unix::io::IntoRawFd as _;
    use std::os::unix::net::UnixStream;

    /// A pipe whose ends close on exec, so that no child another test starts
    /// meanwhile holds one open.
    fn pipe() -> (PipeReader, PipeWriter) {
        std::io::pipe().expect("pipe")
    }

    /// The next `length` bytes of `reader`, as text. Exactly that many are
    /// read, never to end-of-file: a received descriptor is not
    /// close-on-exec, and a child another test starts while one is open
    /// would hold the pipe open past this test.
    fn read_text(reader: &mut impl std::io::Read, length: usize) -> String {
        let mut bytes = vec![0u8; length];
        reader.read_exact(&mut bytes).expect("read the pipe");
        String::from_utf8(bytes).expect("text")
    }

    /// The received descriptors, once there are exactly `expected` of them.
    ///
    /// Any other number means `recv_fds` returned integers that were never
    /// sent as descriptors. Those are leaked, not closed, before the test
    /// fails: closing them could close a descriptor another test owns.
    fn exactly(received: Vec<OwnedFd>, expected: usize) -> Vec<File> {
        let count = received.len();
        if count != expected {
            let numbers: Vec<RawFd> = received.into_iter().map(|fd| fd.into_raw_fd()).collect();
            panic!("{count} descriptors received, not {expected}: {numbers:?}");
        }
        received.into_iter().map(File::from).collect()
    }

    /// The descriptors received are new descriptors for the same open files:
    /// bytes written through a received write end come out of the original
    /// read end, in the order the descriptors were sent; the data sent with
    /// them arrives too.
    #[test]
    fn descriptors_and_their_data_arrive_as_new_descriptors_for_the_same_files() {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let (mut first_read, first_write) = pipe();
        let (mut second_read, second_write) = pipe();
        let sent = send_fds(
            &sender,
            &[first_write.as_raw_fd(), second_write.as_raw_fd()],
            b"two pipes",
        )
        .expect("send two descriptors");
        assert_eq!(sent, b"two pipes".len());
        drop((first_write, second_write));

        let mut data = [0u8; 64];
        let (received, length) = recv_fds(&receiver, 2, &mut data).expect("receive them");
        let mut received = exactly(received, 2).into_iter();
        assert_eq!(&data[..length], b"two pipes");
        let (mut first, mut second) = (received.next().unwrap(), received.next().unwrap());
        first.write_all(b"one").expect("write through the first");
        second.write_all(b"two").expect("write through the second");
        assert_eq!(read_text(&mut first_read, 3), "one");
        assert_eq!(read_text(&mut second_read, 3), "two");
    }

    /// With no data, one byte is sent all the same, since the kernel delivers
    /// a descriptor only with at least one byte of data.
    #[test]
    fn a_descriptor_without_data_is_sent_with_one_byte() {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let (_read, write) = pipe();
        assert_eq!(
            send_fds(&sender, &[write.as_raw_fd()], b"").expect("send"),
            1
        );
        let mut data = [0xffu8; 8];
        let (received, length) = recv_fds(&receiver, 1, &mut data).expect("receive");
        exactly(received, 1);
        assert_eq!((length, data[0]), (1, 0));
    }

    /// Up to [`MAX_FDS_PER_MESSAGE`] descriptors go in one message and all of
    /// them arrive; one more, or none, is refused before anything is sent.
    #[test]
    fn at_most_the_per_message_limit_is_sent() {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let pipes: Vec<(PipeReader, PipeWriter)> =
            (0..=MAX_FDS_PER_MESSAGE).map(|_| pipe()).collect();
        let ends: Vec<RawFd> = pipes.iter().map(|(_, write)| write.as_raw_fd()).collect();

        let too_many = send_fds(&sender, &ends, b"x").expect_err("one more than the limit");
        assert_eq!(too_many.kind(), io::ErrorKind::InvalidInput, "{too_many}");
        let none = send_fds(&sender, &[], b"x").expect_err("no descriptor");
        assert_eq!(none.kind(), io::ErrorKind::InvalidInput, "{none}");

        send_fds(&sender, &ends[..MAX_FDS_PER_MESSAGE], b"x").expect("exactly the limit");
        let mut data = [0u8; 8];
        // More may be asked for; at most the limit is ever received.
        let (received, length) =
            recv_fds(&receiver, MAX_FDS_PER_MESSAGE + 8, &mut data).expect("receive");
        exactly(received, MAX_FDS_PER_MESSAGE);
        assert_eq!(length, 1);
        // Nothing of the refused sends reached the socket.
        receiver.set_nonblocking(true).expect("non-blocking");
        let again = recv_fds(&receiver, 1, &mut data).expect_err("nothing more was sent");
        assert_eq!(again.kind(), io::ErrorKind::WouldBlock, "{again}");
    }

    /// Only `SCM_RIGHTS` messages carry descriptors. A receiver that asked
    /// for the sender's credentials (`SO_PASSCRED`) also gets an
    /// `SCM_CREDENTIALS` message, whose pid, uid and gid are not descriptors.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_credentials_message_is_not_taken_for_descriptors() {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let on: libc::c_int = 1;
        // SAFETY: `on` is a live c_int whose size is passed with it.
        let set = unsafe {
            libc::setsockopt(
                receiver.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        assert_eq!(set, 0, "SO_PASSCRED: {}", io::Error::last_os_error());
        let (mut read, write) = pipe();
        send_fds(&sender, &[write.as_raw_fd()], b"x").expect("send");
        drop(write);

        let mut data = [0u8; 8];
        // Room for every descriptor the limit allows, so that the credentials
        // fit beside the one descriptor and are delivered.
        let (received, _) = recv_fds(&receiver, MAX_FDS_PER_MESSAGE, &mut data).expect("receive");
        let mut received = exactly(received, 1);
        received[0].write_all(b"the pipe").expect("write through it");
        assert_eq!(read_text(&mut read, 8), "the pipe");
    }

    /// The receiver needs room for at least one byte of data; a peer that has
    /// gone sends nothing (no descriptor, no data); and a descriptor that is
    /// not a socket is an error, not a message.
    #[test]
    fn a_receive_that_cannot_carry_a_message_says_so() {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let no_room = recv_fds(&receiver, 1, &mut []).expect_err("an empty data buffer");
        assert_eq!(no_room.kind(), io::ErrorKind::InvalidInput, "{no_room}");

        drop(sender);
        let mut data = [0u8; 8];
        let (received, length) = recv_fds(&receiver, 1, &mut data).expect("the peer's end");
        exactly(received, 0);
        assert_eq!(length, 0);

        let (read, _write) = pipe();
        let not_a_socket = recv_fds(&read, 1, &mut data).expect_err("a pipe is not a socket");
        assert_eq!(
            not_a_socket.raw_os_error(),
            Some(libc::ENOTSOCK),
            "{not_a_socket}"
        );
    }
}
