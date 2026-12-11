// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handing a recorded launch's piped standard input to the command it runs
//! (specs/CLI/direct-launchers.md § "One-shot launches fail fast": "A recorded
//! launch whose own stdin is not a terminal gives that stdin to the agent
//! itself, and still records the session").
//!
//! The recorder runs the command in a pseudo-terminal, through the command
//! supervisor ([`crate::command_supervisor`]). portable-pty makes the
//! terminal the child's standard streams and controlling terminal (fd 0) and
//! closes every other inherited descriptor, so the caller's pipe cannot be
//! inherited across that hop. The recorder therefore offers it on a private
//! socket ([`crate::private_socket`]) named in [`STDIN_HANDOFF_ENV`]; the
//! supervisor, which keeps the terminal as its own fd 0 (its controlling
//! terminal and its hangup watch), receives the very same pipe
//! ([`crate::fd_passing`]) and makes it the command's standard input. The
//! command reads exactly the bytes the caller writes and sees end-of-file when
//! the caller closes its end; its output still goes through the terminal, so
//! the recording is unchanged.
//!
//! Only a pipe or a socket is handed over ([`is_a_stream_from_a_caller`]). A
//! standard input of `/dev/null` or a regular file is how scripts and tests
//! run an interactive launch with no terminal; such a launch keeps the
//! terminal as its agent's input, as it always had.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The variable through which a recorder names the socket that serves its
/// standard input to the command supervisor. The supervisor removes it from
/// the command's environment.
pub const STDIN_HANDOFF_ENV: &str = "AH_RECORDED_STDIN_SOCKET";

/// How long the recorder offers its standard input. The supervisor takes it
/// first thing, before it starts the command.
const OFFER_TIMEOUT: Duration = Duration::from_secs(120);

/// The single byte sent with the descriptor (a message needs one).
const PAYLOAD: &[u8] = b"0";

/// Whether `fd` is a pipe (FIFO) or a socket: the stream a caller feeds a
/// launch through. A terminal, a character device such as `/dev/null`, and a
/// regular file are not.
pub fn is_a_stream_from_a_caller(fd: BorrowedFd<'_>) -> bool {
    // SAFETY: an out-buffer for fstat on a descriptor we borrow.
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut status) } != 0 {
        return false;
    }
    let kind = status.st_mode & libc::S_IFMT;
    kind == libc::S_IFIFO || kind == libc::S_IFSOCK
}

/// Offer a duplicate of `stdin` once, on a thread of its own, from a socket
/// only this user may take it from; return the address for
/// [`STDIN_HANDOFF_ENV`].
pub fn offer(stdin: BorrowedFd<'_>) -> io::Result<PathBuf> {
    let descriptor = stdin.try_clone_to_owned()?;
    let (listener, address, directory) = crate::private_socket::bind("agent-harbor-stdin")?;
    listener.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("recorded-stdin".into())
        .spawn(move || {
            let _directory = directory;
            let deadline = Instant::now() + OFFER_TIMEOUT;
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if crate::private_socket::peer_is_this_user(&stream) {
                            let _ = stream.set_nonblocking(false);
                            if let Err(error) = crate::fd_passing::send_fds(
                                &stream,
                                &[descriptor.as_raw_fd()],
                                PAYLOAD,
                            ) {
                                tracing::warn!(%error, "could not hand the recorded launch its standard input");
                            }
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
            tracing::warn!("the recorded launch did not take its standard input");
        })?;
    Ok(address)
}

/// Take the descriptor offered at `address`.
pub fn take(address: &Path) -> io::Result<OwnedFd> {
    let stream = crate::private_socket::connect(address)?;
    let mut payload = [0u8; PAYLOAD.len()];
    let (mut descriptors, _) = crate::fd_passing::recv_fds(&stream, 1, &mut payload)?;
    descriptors.pop().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the recorder sent no standard input",
        )
    })
}

/// In the command supervisor: when a recorder offered its standard input,
/// take it and make it `command`'s; the variable is removed from the
/// command's environment either way, so nothing further down the tree is
/// named the socket. Without an offer the command keeps the supervisor's
/// standard input (the terminal).
pub fn give_to(command: &mut std::process::Command) -> io::Result<()> {
    let offered = std::env::var_os(STDIN_HANDOFF_ENV);
    command.env_remove(STDIN_HANDOFF_ENV);
    if let Some(address) = offered {
        let descriptor = take(Path::new(&address)).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot take the recorded launch's standard input: {error}"),
            )
        })?;
        command.stdin(std::process::Stdio::from(descriptor));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    /// A pipe and a socket are a caller's stream; `/dev/null` and a regular
    /// file are not.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_pipe_or_a_socket_is_handed_over() {
        let (read, write) = std::io::pipe().unwrap();
        assert!(is_a_stream_from_a_caller(read.as_fd()));
        drop(write);
        let (socket, _other) = UnixStream::pair().unwrap();
        assert!(is_a_stream_from_a_caller(socket.as_fd()));
        let null = std::fs::File::open("/dev/null").unwrap();
        assert!(!is_a_stream_from_a_caller(null.as_fd()));
        let file = tempfile::tempfile().unwrap();
        assert!(!is_a_stream_from_a_caller(file.as_fd()));
    }

    /// The taker gets the same pipe: it reads what the caller writes, and
    /// sees end-of-file once the caller closes its end, even though the
    /// offering process keeps its own copy open.
    #[test]
    #[serial_test::parallel(env)]
    fn the_taker_reads_the_callers_pipe_to_its_end() {
        let (read, mut write) = std::io::pipe().unwrap();
        let address = offer(read.as_fd()).unwrap();
        let taken = take(&address).unwrap();
        drop(read);
        write.write_all(b"one\ntwo\n").unwrap();
        drop(write);
        let mut seen = String::new();
        std::fs::File::from(taken).read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "one\ntwo\n");
    }

    /// The supervisor's side: a command given the offer reads the caller's
    /// pipe as its standard input, and is not named the socket.
    #[test]
    #[serial_test::serial(env)]
    fn a_command_gets_the_offered_stdin_and_not_the_address() {
        let (read, mut write) = std::io::pipe().unwrap();
        let address = offer(read.as_fd()).unwrap();
        drop(read);
        // SAFETY: serialised by `serial(env)`; restored below.
        unsafe { std::env::set_var(STDIN_HANDOFF_ENV, &address) };
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!("cat; echo \"named=${{{STDIN_HANDOFF_ENV}:-}}\""),
        ]);
        command.stdout(std::process::Stdio::piped());
        let given = give_to(&mut command);
        unsafe { std::env::remove_var(STDIN_HANDOFF_ENV) };
        given.unwrap();
        let mut child = command.spawn().unwrap();
        write.write_all(b"question\n").unwrap();
        drop(write);
        let mut seen = String::new();
        child.stdout.take().unwrap().read_to_string(&mut seen).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(seen, "question\nnamed=\n");
    }

    /// With no offer the command keeps the supervisor's standard input.
    #[test]
    #[serial_test::serial(env)]
    fn without_an_offer_nothing_changes() {
        // SAFETY: serialised by `serial(env)`.
        unsafe { std::env::remove_var(STDIN_HANDOFF_ENV) };
        let mut command = std::process::Command::new("true");
        give_to(&mut command).unwrap();
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == STDIN_HANDOFF_ENV && value.is_none())
        );
    }
}
