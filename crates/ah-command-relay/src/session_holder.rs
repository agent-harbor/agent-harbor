// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session holder: the leader of the session a command with a
//! controlling terminal runs in (`specs/Agent-Anti-Halting.md` AAH-AREQ9, §
//! "A controlling terminal for a Claude Code command").
//!
//! Claude Code's Bash tool gives a command no terminal, so a prompt on
//! `/dev/tty` (`sudo`, `ssh`, git credentials, `gpg`) fails at once. The
//! keeper gives such a command a pseudo-terminal as its **controlling
//! terminal only**. A session's controlling terminal is acquired by the
//! session's leader, and when a leader with a controlling terminal exits the
//! kernel sends `SIGHUP` to the terminal's foreground process group (Linux
//! `disassociate_ctty`, the BSDs' `proc_exit`). If the command led the
//! session, its exit would hang up every job it left running in its group
//! (`server &` from a shell without job control), which without a terminal
//! outlives it. So the leader is this holder, a fork of the keeper that runs
//! no other program:
//!
//! ```text
//! keeper ─fork─► holder (setsid, TIOCSCTTY; own group) ─fork+exec─► command (own group, foreground)
//!   ▲                 │
//!   └─ status pipe ───┘  command pid, then its wait status
//! ```
//!
//! The holder starts a session, takes the terminal, forks the command into a
//! process group of its own and makes that the terminal's foreground group,
//! so the command reads the terminal without being stopped and its pid is
//! still its group's id (every `kill(-pid)` path of the relay and the
//! recorder is unchanged). It tells the keeper the command's pid, waits for
//! the command, makes its own group the foreground group again, writes the
//! command's raw wait status and exits: the `SIGHUP` of its exit then reaches
//! only its own group, and the command's leftovers keep running with no
//! controlling terminal, as they would have without one.
//!
//! The status pipe carries two native-endian `i32`s: the command's pid (or
//! `-errno` when the command could not be forked), then its wait status. A
//! holder that ends without the second (it was killed) is the keeper's to
//! handle.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};

use crate::relay::{Invocation, exec_failed, pointers};
use crate::signals::SignalState;

/// A running holder, as the keeper sees it.
#[derive(Debug)]
pub struct Holder {
    /// The holder's pid (the keeper's child; the command's parent).
    pub pid: libc::pid_t,
    /// The command's pid (its process group too).
    pub command: libc::pid_t,
    /// The read end of the status pipe (non-blocking).
    pub status: OwnedFd,
    /// The command's wait status, once known.
    exit: Option<libc::c_int>,
}

/// Start the holder and, under it, the command.
///
/// `slave` is the terminal's slave; `targets` the descriptor each of the
/// command's 0/1/2 gets (`None`: closed). Every close-on-exec descriptor the
/// keeper holds is closed in the holder, which never executes a program to
/// drop them: every descriptor of the keeper's own is close-on-exec, the
/// agent's copies included (`crate::stdio::dup_untraced`), so the holder
/// keeps no copy of anything a harness waits on. A descriptor the agent left
/// inheritable (a `make` jobserver, `LISTEN_FDS`) stays open, and reaches the
/// command as it does without a holder.
///
/// # Errors
///
/// A failure to make the status pipe, to fork the holder, or the holder's
/// report that it could not fork the command.
pub fn spawn(
    slave: RawFd,
    targets: [Option<RawFd>; 3],
    invocation: &Invocation,
    signals: &SignalState,
) -> io::Result<Holder> {
    let (status_read, status_write) = crate::stdio::pipe()?;
    // Everything the children need, prepared before the fork: the keeper is
    // single-threaded, but the children still keep to async-signal-safe calls.
    let argv = pointers(&invocation.argv);
    let env = pointers(&invocation.env);
    let program = &invocation.program;
    let write_end = status_write.as_raw_fd();
    let mut keep: Vec<RawFd> = vec![slave, write_end];
    keep.extend(targets.iter().flatten().copied());
    let to_close: Vec<RawFd> = crate::stdio::open_descriptors()
        .into_iter()
        .filter(|fd| *fd > 2 && !keep.contains(fd))
        // SAFETY: F_GETFD only queries.
        .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } & libc::FD_CLOEXEC != 0)
        .collect();
    // SAFETY: fork in a single-threaded process; the child only makes
    // async-signal-safe calls before `_exit` or `execve`.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // SAFETY: async-signal-safe calls only, in the forked child.
        unsafe {
            hold(
                slave, targets, write_end, &to_close, program, &argv, &env, signals,
            )
        }
    }
    drop(status_write);
    let command = match read_i32(status_read.as_raw_fd()) {
        Ok(command) if command > 0 => command,
        Ok(negative_errno) => {
            reap(pid);
            let errno = if negative_errno < 0 {
                -negative_errno
            } else {
                libc::EIO
            };
            return Err(io::Error::from_raw_os_error(errno));
        }
        Err(error) => {
            reap(pid);
            return Err(error);
        }
    };
    crate::stdio::set_nonblocking(status_read.as_raw_fd())?;
    Ok(Holder {
        pid,
        command,
        status: status_read,
        exit: None,
    })
}

/// The holder's whole life, in the forked child. Never returns.
///
/// # Safety
///
/// Only in a child forked from the single-threaded keeper.
#[allow(clippy::too_many_arguments)]
unsafe fn hold(
    slave: RawFd,
    targets: [Option<RawFd>; 3],
    status: RawFd,
    to_close: &[RawFd],
    program: &std::ffi::CString,
    argv: &[*const libc::c_char],
    env: &[*const libc::c_char],
    signals: &SignalState,
) -> ! {
    // SAFETY: async-signal-safe calls in a forked child (the caller's
    // contract).
    unsafe {
        for fd in to_close {
            libc::close(*fd);
        }
        // The keeper's handlers write to a self-pipe this process no longer
        // has, so every disposition goes back to its default; and every
        // catchable signal is blocked, so only `SIGKILL` ends the holder. A
        // harness's tree kill (Claude Code's timeout `SIGTERM`s every process
        // it finds by parent links) or a command's `kill -USR1 $PPID` then
        // reaches the command alone, as without a holder: the holder's death
        // would hang up the command's group and leave the keeper to kill it.
        // The command restores the agent's signal state before it executes.
        for signal in 1..32 {
            if signal != libc::SIGKILL && signal != libc::SIGSTOP {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
        if libc::setsid() < 0 || libc::ioctl(slave, libc::TIOCSCTTY as _, 0) != 0 {
            write_i32(status, -errno());
            libc::_exit(1);
        }
        let command = libc::fork();
        if command < 0 {
            write_i32(status, -errno());
            libc::_exit(1);
        }
        if command == 0 {
            // The command: a process group of its own (set by both sides, so
            // the group exists before the holder reports the pid), the
            // terminal's foreground group (set here only, before the command
            // runs, so it cannot undo a foreground the command later moves to
            // a job of its own).
            libc::setpgid(0, 0);
            // tcsetpgrp on the session's terminal (inside this function's
            // `unsafe` block).
            with_sigttou_blocked(|| {
                libc::tcsetpgrp(slave, libc::getpid());
            });
            libc::close(status);
            for (target, source) in targets.iter().enumerate() {
                match source {
                    Some(source) => {
                        libc::dup2(*source, target as RawFd);
                    }
                    None => {
                        libc::close(target as RawFd);
                    }
                }
            }
            // The slave is close-on-exec: the command reaches its terminal
            // through `/dev/tty` only.
            signals.restore();
            libc::execve(program.as_ptr(), argv.as_ptr(), env.as_ptr());
            exec_failed(program)
        }
        libc::setpgid(command, command);
        // The command's standard descriptors are its own now.
        for source in targets.iter().flatten() {
            if *source != slave && *source != status {
                libc::close(*source);
            }
        }
        write_i32(status, command);
        let mut wait_status = 0;
        while libc::waitpid(command, &mut wait_status, 0) < 0 {
            if errno() != libc::EINTR {
                // Not ours to wait for any more (it cannot happen for a
                // child): report a SIGKILL death rather than nothing.
                wait_status = libc::SIGKILL;
                break;
            }
        }
        // The foreground goes back to the holder's own group before it exits,
        // so the hang-up of the leader's exit reaches no leftover of the
        // command.
        with_sigttou_blocked(|| {
            libc::tcsetpgrp(slave, libc::getpgrp());
        });
        write_i32(status, wait_status);
        libc::_exit(0)
    }
}

/// Run `f` with `SIGTTOU` blocked: `tcsetpgrp` from a process outside the
/// terminal's foreground group is then allowed instead of stopping it.
///
/// # Safety
///
/// Changes the signal mask around `f`; async-signal-safe.
unsafe fn with_sigttou_blocked(f: impl FnOnce()) {
    // SAFETY: building and applying a one-signal mask, then restoring it.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTTOU);
        libc::sigprocmask(libc::SIG_BLOCK, &set, &mut old);
        f();
        libc::sigprocmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
    }
}

/// Write one native-endian `i32` (async-signal-safe; a pipe write of 4 bytes
/// is atomic).
unsafe fn write_i32(fd: RawFd, value: i32) {
    let bytes = value.to_ne_bytes();
    // SAFETY: writing a stack buffer.
    unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
}

/// Read one native-endian `i32` from a blocking descriptor.
fn read_i32(fd: RawFd) -> io::Result<i32> {
    let mut bytes = [0u8; 4];
    let mut got = 0;
    while got < bytes.len() {
        // SAFETY: reading into a stack buffer.
        let read = unsafe { libc::read(fd, bytes[got..].as_mut_ptr().cast(), bytes.len() - got) };
        if read > 0 {
            got += read as usize;
        } else if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the session holder ended before reporting",
            ));
        } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(i32::from_ne_bytes(bytes))
}

impl Holder {
    /// The command's wait status, once the holder reported it; reaps the
    /// holder when it has exited. `Some(SIGKILL)` when the holder ended
    /// without reporting (it was killed): the keeper then kills the command's
    /// group, which nobody can wait for any more. Once known, the same status
    /// is returned on every later call.
    pub fn poll_exit(&mut self, buffer: &mut Vec<u8>) -> Option<libc::c_int> {
        if let Some(exit) = self.exit {
            self.try_reap();
            return Some(exit);
        }
        let holder_gone = self.try_reap();
        loop {
            let mut chunk = [0u8; 16];
            // SAFETY: a non-blocking read into a stack buffer.
            let read = unsafe {
                libc::read(
                    self.status.as_raw_fd(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len(),
                )
            };
            if read <= 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read as usize]);
        }
        if buffer.len() >= 4 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(&buffer[..4]);
            self.exit = Some(i32::from_ne_bytes(bytes));
        } else if holder_gone {
            // SAFETY: kill(2) on the command's group, which nobody reaps now.
            unsafe { libc::kill(-self.command, libc::SIGKILL) };
            self.exit = Some(libc::SIGKILL);
        }
        self.exit
    }

    /// Reap the holder without blocking; whether it has exited (now or
    /// before).
    pub fn try_reap(&mut self) -> bool {
        if self.pid <= 0 {
            return true;
        }
        let mut status = 0;
        // SAFETY: waitpid on the keeper's own child (never 0 or -1 here),
        // without blocking.
        let reaped = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        if reaped == self.pid || reaped < 0 {
            self.pid = 0;
            return true;
        }
        false
    }
}

/// Wait for `pid` (a child), at most 2 s, then leave it.
fn reap(pid: libc::pid_t) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut status = 0;
    while std::time::Instant::now() < deadline {
        // SAFETY: waitpid on our child, without blocking.
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if reaped == pid || reaped < 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn errno() -> libc::c_int {
    io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// A new pseudo-terminal for a command's controlling terminal: `(master,
/// slave)`, both close-on-exec, the master non-blocking, sized 80 × 24 (a
/// terminal nobody sized reports 0 × 0, which some prompts render badly).
///
/// # Errors
///
/// The pseudo-terminal calls' errors.
pub fn controlling_pty() -> io::Result<(OwnedFd, OwnedFd)> {
    let (master, slave) = crate::keeper::open_pty()?;
    let size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: setting the window size of a terminal we own.
    unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    crate::stdio::set_nonblocking(master.as_raw_fd())?;
    Ok((master, slave))
}
