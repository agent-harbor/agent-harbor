// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The messages the relay, its keeper and the recorder exchange, and their
//! framing.
//!
//! Every message is one **frame**: a 4-byte big-endian length followed by
//! that many bytes of JSON. Frames travel over `AF_UNIX` stream sockets — a
//! `socketpair` between the relay and its keeper, a connection from the
//! keeper to the recorder's takeover socket — and a frame may carry open file
//! descriptors as `SCM_RIGHTS` ancillary data (the command's I/O handed to
//! the recorder at a takeover), sent with the frame's first byte
//! (<https://man7.org/linux/man-pages/man7/unix.7.html>, "Ancillary
//! messages"). The receiver queues every descriptor it is handed and a
//! message that announces descriptors ([`DetachedIo::fd_count`]) takes them
//! from the queue, so a read that splits or joins frames never mixes them up.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The protocol version a keeper announces in [`KeeperMessage::Hello`].
///
/// 2: `Started` names the command's session holder, and a keeper can hand
/// over a controlling terminal with pipes (`DetachedIo::ControllingTerminal`).
pub const PROTOCOL_VERSION: u32 = 2;

/// The largest frame either side accepts (a rendered `[AH-ANTI-HALT]` block
/// is a few kilobytes; the output tail at most [`OUTPUT_TAIL_BYTES`]).
pub const MAX_FRAME: usize = 1 << 20;

/// The most descriptors one frame carries (a PTY master, or a command's
/// standard input and two outputs).
pub const MAX_FDS: usize = 4;

/// How much of the output relayed to the agent a keeper keeps, for the
/// block's "LAST OUTPUT" section.
pub const OUTPUT_TAIL_BYTES: usize = 4096;

/// What a keeper tells the recorder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeeperMessage {
    /// The first message on a connection: the relay asks whether the
    /// recorder takes commands over in this session. Answered by
    /// [`RecorderMessage::HelloAck`]; without an acceptance the relay does
    /// not interpose.
    Hello {
        /// [`PROTOCOL_VERSION`].
        version: u32,
        /// The relay's pid (the agent's direct child).
        relay_pid: u32,
    },
    /// The real command runs: the recorder can take it over by its pid (the
    /// pid the live monitor names it by).
    Started {
        /// The keeper's pid (the command's parent, or its session holder's).
        keeper_pid: u32,
        /// The command's pid: its process group id too, and its session id
        /// unless it has a session holder.
        command_pid: u32,
        /// Whether the command runs on a pseudo-terminal the keeper owns.
        terminal: bool,
        /// The command's session holder (its parent, the keeper's child, the
        /// leader of its session), when the keeper gave it a controlling
        /// terminal ([`crate::session_holder`]).
        #[serde(default)]
        session_holder: Option<u32>,
    },
    /// The keeper stopped relaying and hands the command's I/O over (the
    /// frame carries [`DetachedIo::fd_count`] descriptors). Nothing has
    /// reached the agent yet: the recorder answers [`RecorderMessage::Commit`]
    /// or [`RecorderMessage::Abort`].
    Detached {
        /// What the descriptors are.
        io: DetachedIo,
        /// The last bytes relayed to the agent's standard output, at most
        /// [`OUTPUT_TAIL_BYTES`].
        tail: Vec<u8>,
    },
    /// The keeper will not detach the command (it ended, its relay is gone,
    /// or the takeover could not be prepared); it keeps relaying.
    Refused {
        /// Why, for the recorder's log.
        reason: String,
    },
    /// The command left the agent: the keeper left the agent's session and
    /// process group and closed every copy of the agent's descriptors, and
    /// the relay was told to return the block with exit 119.
    Committed {
        /// Whether the relay confirmed it wrote the block and is exiting.
        relay_released: bool,
    },
    /// The command (taken over) exited; its raw `waitpid` status.
    Exited {
        /// The raw wait status.
        wait_status: i32,
    },
    /// The keeper is done (the command and everything left in its process
    /// group are gone) and exits normally.
    Goodbye,
}

/// What the recorder tells a keeper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecorderMessage {
    /// The answer to [`KeeperMessage::Hello`].
    HelloAck {
        /// Whether the recorder takes commands over in this session.
        accepted: bool,
    },
    /// Stop relaying and hand the command's I/O over (phase one).
    Detach,
    /// Release the agent's tool call with `block` (phase two).
    Commit {
        /// The rendered `[AH-ANTI-HALT]` block, written to the agent's
        /// standard output.
        block: String,
        /// The exit code the relay exits with (normally, never by a signal):
        /// the synthetic code of a taken-over command.
        exit_code: i32,
    },
    /// Resume relaying: the recorder will not take the command over.
    Abort,
}

/// The command's I/O a [`KeeperMessage::Detached`] frame carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DetachedIo {
    /// One descriptor: the master of the pseudo-terminal the command runs on.
    Terminal {
        /// The terminal's columns.
        cols: u16,
        /// The terminal's rows.
        rows: u16,
    },
    /// The write end of the command's standard input (when the keeper relayed
    /// one), then the read end of each of its relayed outputs.
    Pipes {
        /// Whether the first descriptor is the command's standard input.
        stdin: bool,
        /// How many output read ends follow (standard output, then standard
        /// error when relayed apart from it).
        outputs: u8,
    },
    /// The master of the pseudo-terminal that is the command's controlling
    /// terminal only (a Claude Code command; `specs/Agent-Anti-Halting.md`
    /// AAH-AREQ9), then the command's pipes as for [`Self::Pipes`]. The
    /// detachment's tail is terminal output: the pipes' newlines are written
    /// into it as a terminal writes them.
    ControllingTerminal {
        /// The terminal's columns.
        cols: u16,
        /// The terminal's rows.
        rows: u16,
        /// Whether a write end of the command's standard input follows the
        /// master.
        stdin: bool,
        /// How many output read ends follow.
        outputs: u8,
    },
}

impl DetachedIo {
    /// How many descriptors the frame carries.
    #[must_use]
    pub fn fd_count(&self) -> usize {
        match self {
            Self::Terminal { .. } => 1,
            Self::Pipes { stdin, outputs } => usize::from(*stdin) + usize::from(*outputs),
            Self::ControllingTerminal { stdin, outputs, .. } => {
                1 + usize::from(*stdin) + usize::from(*outputs)
            }
        }
    }
}

/// What a keeper tells its relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToRelay {
    /// The command runs as `command_pid` (its process group): where the
    /// relay forwards the signals it receives.
    Started {
        /// The command's pid.
        command_pid: u32,
    },
    /// The command exited with this raw wait status: the relay exits the
    /// same way.
    Exited {
        /// The raw wait status.
        wait_status: i32,
    },
    /// The command was taken over: write `block` to standard output (after a
    /// newline when `newline_first`) and exit normally with `exit_code`.
    Release {
        /// The `[AH-ANTI-HALT]` block.
        block: String,
        /// Whether the output so far ended mid-line.
        newline_first: bool,
        /// The synthetic exit code.
        exit_code: i32,
    },
}

/// What a relay tells its keeper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToKeeper {
    /// The block was written; the relay exits with the synthetic code.
    Released,
}

/// A protocol error: a malformed frame or an I/O failure.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// The socket failed.
    #[error("takeover protocol I/O: {0}")]
    Io(#[from] io::Error),
    /// A frame was not valid JSON for the expected message.
    #[error("takeover protocol: malformed message: {0}")]
    Malformed(#[from] serde_json::Error),
    /// A frame announced more than [`MAX_FRAME`] bytes.
    #[error("takeover protocol: a frame of {0} bytes exceeds the limit")]
    TooLarge(usize),
    /// The peer closed the connection.
    #[error("takeover protocol: the peer closed the connection")]
    Closed,
    /// No complete message arrived in time.
    #[error("takeover protocol: no answer within {0:?}")]
    TimedOut(Duration),
}

/// Encode `message` as one frame.
///
/// # Errors
///
/// [`ProtocolError::Malformed`] if it cannot be serialized,
/// [`ProtocolError::TooLarge`] past [`MAX_FRAME`].
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, ProtocolError> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_FRAME {
        return Err(ProtocolError::TooLarge(body.len()));
    }
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Send `message` on the stream socket `socket`, with `fds` attached to its
/// first byte. Blocks until the whole frame is written (the socket's send
/// timeout, when one is set, bounds it).
///
/// # Errors
///
/// [`ProtocolError::Io`] (`EPIPE` when the peer is gone; a send timeout as
/// `WouldBlock`).
pub fn send<T: Serialize>(socket: RawFd, message: &T, fds: &[RawFd]) -> Result<(), ProtocolError> {
    let frame = encode(message)?;
    let mut sent = sendmsg_with_fds(socket, &frame, fds)?;
    while sent < frame.len() {
        sent += sendmsg_with_fds(socket, &frame[sent..], &[])?;
    }
    Ok(())
}

/// One `sendmsg(2)`, retried on `EINTR`; returns the bytes written.
fn sendmsg_with_fds(socket: RawFd, data: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    assert!(
        fds.len() <= MAX_FDS,
        "at most {MAX_FDS} descriptors per frame"
    );
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    // A buffer large enough for MAX_FDS descriptors, aligned for cmsghdr.
    let mut control = [0u64; 16];
    // SAFETY: an all-zero msghdr is a valid initial value.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iov;
    header.msg_iovlen = 1;
    if !fds.is_empty() {
        let payload = std::mem::size_of_val(fds);
        // SAFETY: CMSG_SPACE/CMSG_LEN are pure size computations.
        let space = unsafe { libc::CMSG_SPACE(payload as u32) } as usize;
        assert!(space <= std::mem::size_of_val(&control));
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = space as _;
        // SAFETY: msg_control points at `space` writable, aligned bytes, so
        // CMSG_FIRSTHDR returns a header inside it with room for the payload.
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&header);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                payload,
            );
        }
    }
    loop {
        // SAFETY: `header` describes live buffers for the duration of the call.
        let sent = unsafe { libc::sendmsg(socket, &header, SEND_FLAGS) };
        if sent >= 0 {
            return Ok(sent as usize);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// `MSG_NOSIGNAL` where it exists: a peer that is gone is an `EPIPE`, never a
/// `SIGPIPE` (macOS has no such flag; [`no_sigpipe`] sets the socket option
/// instead).
#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND_FLAGS: libc::c_int = 0;

/// Make writes to a peer that is gone fail with `EPIPE` instead of raising
/// `SIGPIPE` (macOS: `SO_NOSIGPIPE`; elsewhere every send passes
/// `MSG_NOSIGNAL`).
pub fn no_sigpipe(socket: RawFd) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let on: libc::c_int = 1;
        // SAFETY: setsockopt with a valid int option value.
        unsafe {
            libc::setsockopt(
                socket,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    let _ = socket;
}

/// Accumulates frames (and the descriptors that came with them) read from a
/// stream socket.
///
/// Descriptors are **bounded**: a peer may attach them to any frame, so the
/// queue never holds more than [`MAX_FDS`] (anything beyond is closed at
/// once) and a truncated control message is a protocol error. Without that a
/// peer could hand over descriptors faster than they are taken and exhaust
/// the recorder's file-descriptor limit.
#[derive(Debug, Default)]
pub struct FrameReader {
    buffer: Vec<u8>,
    fds: VecDeque<OwnedFd>,
    closed: bool,
    /// A descriptor was dropped (over the bound) or the kernel truncated the
    /// control data: the peer is not following the protocol.
    abused: bool,
}

impl FrameReader {
    /// An empty reader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the peer closed the connection (after the buffered frames).
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Read what `socket` has (one `recvmsg(2)`), keeping any descriptors it
    /// carried. Returns the bytes read; 0 means the peer closed the
    /// connection. A non-blocking socket with nothing to read is
    /// `WouldBlock`.
    ///
    /// # Errors
    ///
    /// The socket's error.
    pub fn fill(&mut self, socket: RawFd) -> io::Result<usize> {
        let mut data = [0u8; 16 * 1024];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        let mut control = [0u64; 16];
        // SAFETY: an all-zero msghdr is a valid initial value.
        let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
        header.msg_iov = &mut iov;
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = std::mem::size_of_val(&control) as _;
        let read = loop {
            // SAFETY: `header` describes live, writable buffers.
            let read = unsafe { libc::recvmsg(socket, &mut header, RECV_FLAGS) };
            if read >= 0 {
                break read as usize;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        };
        // SAFETY: the kernel filled `header`'s control buffer; the CMSG
        // macros walk it within msg_controllen.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&header);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let data_ptr = libc::CMSG_DATA(cmsg);
                    let header_len = data_ptr as usize - cmsg as usize;
                    let count = ((*cmsg).cmsg_len as usize).saturating_sub(header_len)
                        / std::mem::size_of::<RawFd>();
                    for index in 0..count {
                        let fd = std::ptr::read_unaligned(data_ptr.cast::<RawFd>().add(index));
                        set_cloexec(fd);
                        let received = OwnedFd::from_raw_fd(fd);
                        if self.fds.len() >= MAX_FDS {
                            // Closed by the drop: a peer does not get to make
                            // this process run out of descriptors.
                            self.abused = true;
                            drop(received);
                            continue;
                        }
                        self.fds.push_back(received);
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&header, cmsg);
            }
        }
        if header.msg_flags & libc::MSG_CTRUNC != 0 {
            // The kernel dropped descriptors that did not fit: whatever the
            // peer meant to send, this connection can no longer be trusted to
            // carry a command's I/O.
            self.abused = true;
        }
        if read == 0 {
            self.closed = true;
        }
        self.buffer.extend_from_slice(&data[..read]);
        Ok(read)
    }

    /// Whether the peer attached more descriptors than the protocol allows,
    /// or the kernel truncated its control data.
    #[must_use]
    pub fn abused(&self) -> bool {
        self.abused
    }

    /// Close every descriptor received so far: a message that announces none
    /// must leave none queued.
    pub fn discard_fds(&mut self) {
        self.fds.clear();
    }

    /// The next complete message, if one is buffered. (Not `next`: this is
    /// not an iterator — it decodes one frame of a chosen message type.)
    ///
    /// # Errors
    ///
    /// [`ProtocolError::TooLarge`] / [`ProtocolError::Malformed`]: the stream
    /// is unusable.
    pub fn next_message<T: DeserializeOwned>(&mut self) -> Result<Option<T>, ProtocolError> {
        if self.buffer.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([
            self.buffer[0],
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
        ]) as usize;
        if len > MAX_FRAME {
            return Err(ProtocolError::TooLarge(len));
        }
        if self.buffer.len() < 4 + len {
            return Ok(None);
        }
        let message = serde_json::from_slice(&self.buffer[4..4 + len]);
        self.buffer.drain(..4 + len);
        Ok(Some(message?))
    }

    /// Take `count` of the descriptors received so far (fewer when fewer
    /// arrived).
    pub fn take_fds(&mut self, count: usize) -> Vec<OwnedFd> {
        let count = count.min(self.fds.len());
        self.fds.drain(..count).collect()
    }

    /// Wait (at most `timeout`) for the next message on the blocking-or-not
    /// `socket`.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::TimedOut`], [`ProtocolError::Closed`], or the
    /// socket's / decoder's error.
    pub fn recv<T: DeserializeOwned>(
        &mut self,
        socket: RawFd,
        timeout: Duration,
    ) -> Result<T, ProtocolError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(message) = self.next_message()? {
                return Ok(message);
            }
            if self.closed {
                return Err(ProtocolError::Closed);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !wait_readable(socket, left)? {
                return Err(ProtocolError::TimedOut(timeout));
            }
            match self.fill(socket) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// `MSG_CMSG_CLOEXEC` where it exists, so a received descriptor is never
/// inherited across an `exec` in the window before [`set_cloexec`].
#[cfg(any(target_os = "linux", target_os = "android"))]
const RECV_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const RECV_FLAGS: libc::c_int = 0;

/// Wait until `fd` is readable (or hung up), at most `timeout`. Returns
/// whether it is.
///
/// # Errors
///
/// `poll(2)`'s error.
pub fn wait_readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = left.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
        if ready > 0 {
            return Ok(true);
        }
        if ready == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Set `FD_CLOEXEC` on `fd`.
pub fn set_cloexec(fd: RawFd) {
    // SAFETY: fcntl on an fd the caller owns; a failure leaves it unchanged.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// A connected `AF_UNIX` stream socket pair, both ends close-on-exec.
///
/// # Errors
///
/// `socketpair(2)`'s error.
pub fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` has room for the two descriptors.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are owned here.
    let pair = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    set_cloexec(pair.0.as_raw_fd());
    set_cloexec(pair.1.as_raw_fd());
    no_sigpipe(pair.0.as_raw_fd());
    no_sigpipe(pair.1.as_raw_fd());
    Ok(pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames survive a stream that splits and joins them, and descriptors
    /// travel with the frame that announced them.
    #[test]
    fn frames_and_descriptors_round_trip_over_a_stream() {
        let (left, right) = socket_pair().expect("socketpair");
        let (pipe_read, pipe_write) = {
            let mut fds = [0 as RawFd; 2];
            // SAFETY: room for two descriptors.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            // SAFETY: freshly created and owned here.
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
        };
        send(
            left.as_raw_fd(),
            &KeeperMessage::Hello {
                version: PROTOCOL_VERSION,
                relay_pid: 42,
            },
            &[],
        )
        .expect("send hello");
        send(
            left.as_raw_fd(),
            &KeeperMessage::Detached {
                io: DetachedIo::Pipes {
                    stdin: false,
                    outputs: 1,
                },
                tail: b"prompt> ".to_vec(),
            },
            &[pipe_read.as_raw_fd()],
        )
        .expect("send detached");
        drop(pipe_read);
        drop(left);
        let mut reader = FrameReader::new();
        let hello: KeeperMessage =
            reader.recv(right.as_raw_fd(), Duration::from_secs(5)).expect("hello");
        assert_eq!(
            hello,
            KeeperMessage::Hello {
                version: PROTOCOL_VERSION,
                relay_pid: 42
            }
        );
        let detached: KeeperMessage =
            reader.recv(right.as_raw_fd(), Duration::from_secs(5)).expect("detached");
        let KeeperMessage::Detached { io, tail } = detached else {
            panic!("expected Detached, got {detached:?}");
        };
        assert_eq!(tail, b"prompt> ");
        let fds = reader.take_fds(io.fd_count());
        assert_eq!(fds.len(), 1, "the descriptor travelled with its frame");
        // The received descriptor is the pipe's read end.
        // SAFETY: writing a few bytes to an owned pipe write end.
        assert_eq!(
            unsafe { libc::write(pipe_write.as_raw_fd(), b"x".as_ptr().cast(), 1) },
            1
        );
        let mut byte = [0u8; 1];
        // SAFETY: reading into a one-byte buffer from an owned fd.
        assert_eq!(
            unsafe { libc::read(fds[0].as_raw_fd(), byte.as_mut_ptr().cast(), 1) },
            1
        );
        assert_eq!(&byte, b"x");
        let closed = reader.recv::<KeeperMessage>(right.as_raw_fd(), Duration::from_secs(5));
        assert!(matches!(closed, Err(ProtocolError::Closed)), "{closed:?}");
    }

    /// A peer may attach descriptors to any frame, so the reader bounds what
    /// it keeps: past [`MAX_FDS`] they are closed at once and the connection
    /// is marked as not following the protocol, and a message that announces
    /// none leaves none queued. Without the bound a peer could hand over
    /// descriptors faster than they are taken and exhaust the recorder's
    /// file-descriptor limit.
    #[test]
    fn descriptors_a_peer_attaches_are_bounded_and_discardable() {
        let (left, right) = socket_pair().expect("socketpair");
        let spare = || {
            let (read, write) = crate::stdio::pipe().expect("pipe");
            std::mem::forget(write);
            read
        };
        let held: Vec<OwnedFd> = (0..6).map(|_| spare()).collect();
        let raw: Vec<RawFd> = held.iter().map(AsRawFd::as_raw_fd).collect();
        // Two frames of three descriptors each: six in all, past the bound.
        for chunk in raw.chunks(3) {
            send(
                left.as_raw_fd(),
                &KeeperMessage::Hello {
                    version: PROTOCOL_VERSION,
                    relay_pid: 1,
                },
                chunk,
            )
            .expect("send with descriptors");
        }
        // Closed so the reader sees end-of-file instead of blocking once it
        // has taken everything the peer sent.
        drop(left);
        let mut reader = FrameReader::new();
        while !reader.is_closed() && reader.fill(right.as_raw_fd()).unwrap_or(0) > 0 {}
        assert_eq!(
            reader.fds.len(),
            MAX_FDS,
            "the queue never grows past the bound"
        );
        assert!(
            reader.abused(),
            "and the peer that went past it is marked as not following the protocol"
        );
        // A message that announces no descriptors must leave none queued.
        reader.discard_fds();
        assert_eq!(reader.fds.len(), 0);
        drop(held);
    }

    /// An oversized frame is refused instead of buffered without bound.
    #[test]
    fn an_oversized_frame_is_refused() {
        let mut reader = FrameReader::new();
        reader.buffer.extend_from_slice(&((MAX_FRAME as u32) + 1).to_be_bytes());
        assert!(matches!(
            reader.next_message::<KeeperMessage>(),
            Err(ProtocolError::TooLarge(_))
        ));
    }
}
