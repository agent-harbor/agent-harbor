// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The group watchdog: a small process in an agent's process group that
//! retires the group once the process that started the agent is gone, however
//! it ended, `SIGKILL` included (`specs/ACP.md` § "Adapter Process Lifetime").
//!
//! An ACP access point starts each adapter as the leader of a process group of
//! its own ([`super::ProcessGroupRegistry::spawn`]). Its orderly stop retires
//! those groups itself, but a process that is killed runs no code, and the
//! only thing an adapter then notices is that its standard input closed. An
//! adapter that does not act on end of input (busy in a tool call, or written
//! not to) would keep running with its agent, its model session and the
//! credentials projected for it.
//!
//! The owner therefore starts, right after each adapter, this watchdog: a
//! fresh run of the owner's own executable with the reserved `argv[1]`
//! [`ARGUMENT`], which [`main_if_requested`] serves before the program does
//! anything else. Its design follows the plugin host's reaper
//! (`ah_plugin_host::process::reaper`), which watches its owner the same way:
//!
//! * **It joins the adapter's process group** (`setpgid` at spawn). It never
//!   signals anything but its own group (`kill(0, …)`), so it cannot reach the
//!   owner, another adapter or an unrelated process; and while it is a member
//!   the group's ID, which is the adapter leader's PID, cannot be recycled,
//!   even after the leader has been reaped.
//! * **End of file on its standard input means "retire the group".** The
//!   write end of that pipe is held only by the owner. The owner closes it to
//!   retire the group in an orderly way, and the kernel closes it when the
//!   owner dies, `SIGKILL` included, on every Unix. Any byte read means the
//!   same, so the owner can ask even if a copy of the write end leaked into
//!   another child of the owner (a concurrent spawn on a platform without
//!   atomic close-on-exec pipes).
//! * **It also checks its parent** once per [`PARENT_CHECK_INTERVAL`]: once
//!   the owner is gone the watchdog is reparented, so `getppid()` changes.
//!   That bounds the detection even when a leaked copy of the pipe keeps it
//!   from reaching end of file.
//! * **It retires the group as an ACP client retires its agent's**
//!   (`specs/REST-Service/API.md` § "Task-level Pause / Resume / Stop"):
//!   up to [`super::INPUT_CLOSE_GRACE`] for the leader to exit on its own
//!   (the owner's death closed the leader's input too), then `SIGTERM` to the
//!   group, up to [`super::TERMINATION_GRACE`] for the leader, then `SIGKILL`
//!   to the group, which ends the watchdog with it.
//!
//! Linux's `PR_SET_PDEATHSIG` was not used: it fires on the death of the
//! *thread* that forked the child, which in a Tokio runtime is any worker
//! thread, and it reaches only the process it is set on, not the group.
//! macOS has no equivalent. A pipe's end of file is the one parent-death
//! signal both platforms deliver alike.
//!
//! The watchdog is a fresh program (`posix_spawn`, no fork-only image), so it
//! costs what loading the executable costs, independent of the owner's heap;
//! it holds no descriptor of the owner's but its own two pipe ends (it starts
//! with an empty environment and `/` as its working directory, so it holds no
//! workspace either).

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::{INPUT_CLOSE_GRACE, ProcessGroupRegistration, TERMINATION_GRACE};

/// The reserved `argv[1]` that runs an executable as a group watchdog. The
/// version suffix changes whenever the owner/watchdog protocol does, so an
/// executable of another version never mistakes the request for its own.
pub const ARGUMENT: &str = "__ah-watch-agent-group-v1";

/// How often the watchdog checks that its parent is still the owner, besides
/// waiting for end of file on its input.
pub const PARENT_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// The byte the watchdog writes once it has joined the group and ignores the
/// polite signals: from then on, the owner's death retires the group.
const ARMED: u8 = b'a';

/// How often the leader is probed while it is given its grace.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Serve as a group watchdog if this process was started as one; otherwise
/// return at once. Call it first thing in `main`, before the program starts
/// threads, reads configuration or builds an async runtime: in watchdog mode it
/// never returns.
pub fn main_if_requested() {
    let mut args = std::env::args_os();
    let _program = args.next();
    if args.next().is_none_or(|first| first != ARGUMENT) {
        return;
    }
    let owner = args
        .next()
        .and_then(|value| value.to_str().and_then(|text| text.parse::<libc::pid_t>().ok()));
    let code = match owner {
        Some(owner) if owner > 1 => serve(owner),
        _ => 2,
    };
    // SAFETY: ending this single-purpose process; nothing to flush.
    unsafe { libc::_exit(code) }
}

/// The watchdog's body. Returns only when it refuses to serve (its exit
/// status); otherwise it ends by the `SIGKILL` it sends its own group.
fn serve(owner: libc::pid_t) -> i32 {
    // SAFETY: plain process-metadata queries.
    let (me, group, owner_group) =
        unsafe { (libc::getpid(), libc::getpgrp(), libc::getpgid(owner)) };
    // Only ever a member of a group someone else leads, and never the owner's
    // own group: `kill(0, …)` below must reach the agent's group and nothing
    // else.
    if group <= 1 || group == me || group == owner_group {
        return 2;
    }
    for signal in [
        libc::SIGTERM,
        libc::SIGINT,
        libc::SIGHUP,
        libc::SIGQUIT,
        libc::SIGPIPE,
    ] {
        // SAFETY: setting a disposition; the group's own SIGTERM must not end
        // the watchdog before it sends the SIGKILL.
        if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
            return 2;
        }
    }
    // Tell the owner it is armed, and let go of the pipe.
    // SAFETY: writing one byte from a valid buffer to our standard output.
    let armed = unsafe { libc::write(1, [ARMED].as_ptr().cast(), 1) } == 1;
    // SAFETY: closing our own standard output, which we no longer use.
    unsafe { libc::close(1) };
    if armed {
        wait_for_retirement(owner);
    }
    retire_own_group(group);
    0
}

/// Block until the owner asks for retirement or is gone: end of file or a
/// byte on standard input, an error reading it, or a parent other than the
/// owner.
fn wait_for_retirement(owner: libc::pid_t) {
    let timeout = i32::try_from(PARENT_CHECK_INTERVAL.as_millis()).unwrap_or(i32::MAX);
    loop {
        // SAFETY: a parent-PID query.
        if unsafe { libc::getppid() } != owner {
            return;
        }
        let mut poll = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
        if ready > 0 {
            // Readable, hung up or failed: every case asks for retirement.
            return;
        }
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Retire the watchdog's own process group, which is the agent's: up to
/// [`INPUT_CLOSE_GRACE`] for the leader to exit, `SIGTERM`, up to
/// [`TERMINATION_GRACE`], then `SIGKILL`, which ends the watchdog too.
fn retire_own_group(leader: libc::pid_t) {
    wait_for_leader(leader, INPUT_CLOSE_GRACE);
    // SAFETY: `0` names this process's own group, the agent's.
    unsafe { libc::kill(0, libc::SIGTERM) };
    wait_for_leader(leader, TERMINATION_GRACE);
    // Unconditionally: a leader that exited may have left a payload in the
    // group, busy or ignoring SIGTERM.
    // SAFETY: as above; this ends the watchdog as well.
    unsafe { libc::kill(0, libc::SIGKILL) };
}

/// Wait up to `grace` for `leader` to stop running.
fn wait_for_leader(leader: libc::pid_t, grace: Duration) {
    let deadline = Instant::now() + grace;
    while leader_runs(leader) && Instant::now() < deadline {
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Whether `leader` still runs. Its PID cannot name another process: it is
/// this group's ID, and a group with a member (this watchdog) keeps its ID
/// reserved. A zombie leader (exited, its parent has not reaped it yet) does
/// not run.
fn leader_runs(leader: libc::pid_t) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{leader}/stat")) {
        return stat
            .rsplit_once(") ")
            .and_then(|(_, fields)| fields.chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X');
    }
    // SAFETY: signal 0 only probes. Darwin answers ESRCH for a zombie.
    let signalled = unsafe { libc::kill(leader, 0) } == 0;
    signalled || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// How long the owner waits for a starting watchdog to report that it is
/// armed. The watchdog is a fresh run of a large executable, so a loaded host
/// can take a while.
pub const ARM_TIMEOUT: Duration = Duration::from_secs(30);

/// The owner's handle on the watchdog of one agent group.
///
/// Dropping it asks the watchdog to retire the group (its input closes) and
/// lets the watchdog go without waiting; Tokio reaps it once it exits. Use
/// [`Self::retire`] to wait for the retirement.
#[derive(Debug)]
pub struct GroupWatchdog {
    child: Child,
    /// The write end of the watchdog's input; closing it retires the group.
    input: Option<ChildStdin>,
    /// The watchdog's output, read once for the armed byte.
    output: Option<ChildStdout>,
}

impl GroupWatchdog {
    /// Start the watchdog of `group` from `program` (the owner's own
    /// executable, which calls [`main_if_requested`] first thing in `main`).
    /// It is not armed until [`Self::armed`] returns.
    ///
    /// # Errors
    ///
    /// The spawn's error. Joining the group fails (`EPERM`) when every member
    /// of the group has already exited.
    pub fn spawn(program: &Path, group: &ProcessGroupRegistration) -> io::Result<Self> {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: a PID query.
        let owner = unsafe { libc::getpid() };
        let mut command = Command::new(program);
        command
            .arg(ARGUMENT)
            .arg(owner.to_string())
            .env_clear()
            .current_dir("/")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            // Dropping the handle must not kill the watchdog: its own exit,
            // after the retirement, is the point.
            .kill_on_drop(false);
        command.as_std_mut().process_group(group.group_id());
        let mut child = command.spawn()?;
        let input = child.stdin.take();
        let output = child.stdout.take();
        Ok(Self {
            child,
            input,
            output,
        })
    }

    /// Wait until the watchdog reports that it is armed, at most `timeout`.
    ///
    /// # Errors
    ///
    /// The watchdog exited, refused to serve (not started into a group of
    /// its own owner's agent, or an executable without the hook), or did not
    /// answer within `timeout`.
    pub async fn armed(&mut self, timeout: Duration) -> io::Result<()> {
        let mut output = self
            .output
            .take()
            .ok_or_else(|| io::Error::other("the group watchdog was already armed"))?;
        let mut byte = [0_u8; 1];
        let read =
            tokio::time::timeout(timeout, output.read(&mut byte)).await.map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("the group watchdog was not armed within {timeout:?}"),
                )
            })??;
        if read == 1 && byte[0] == ARMED {
            Ok(())
        } else {
            Err(io::Error::other(
                "the group watchdog exited without arming (an executable without its hook?)",
            ))
        }
    }

    /// Ask the watchdog to retire the group now: one byte, then end of file.
    fn request_retirement(&mut self) {
        if let Some(input) = self.input.take() {
            use std::os::fd::AsRawFd as _;
            // A one-byte write to a pipe nobody has written to cannot block
            // or be partial; failure (the watchdog is gone) changes nothing.
            // SAFETY: writing one byte from a valid buffer to our pipe end.
            let _ = unsafe { libc::write(input.as_raw_fd(), [b'r'].as_ptr().cast(), 1) };
            drop(input);
        }
    }

    /// Ask the watchdog to retire the group and wait, at most `bound`, for it
    /// to finish (it ends with the group's `SIGKILL`). Whether it finished.
    pub async fn retire(&mut self, bound: Duration) -> bool {
        self.request_retirement();
        matches!(
            tokio::time::timeout(bound, self.child.wait()).await,
            Ok(Ok(_))
        )
    }

    /// Kill the watchdog itself (never its group) and reap it.
    pub async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

impl Drop for GroupWatchdog {
    fn drop(&mut self) {
        self.request_retirement();
    }
}
