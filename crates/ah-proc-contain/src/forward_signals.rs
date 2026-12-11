// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Termination signals sent to a launcher reach the command it waits for.
//!
//! `sandbox_core::process::ProcessManager::exec_as_pid1_status` is how a
//! *transparent* launcher runs its command: `ah branch exec`, and an agent
//! launcher that re-runs itself inside a branch view. [`run_as_stand_in`] is
//! the same for a launcher that waits for a plain child: `ah agent start`
//! waiting for its request-capture wrapper, and the wrapper waiting for the
//! agent. Callers know only
//! the launcher's PID. A `SIGTERM` from a daemon stopping the session, or a
//! `SIGHUP` from a closed terminal, used to kill the launcher with the default
//! action and leave the command running, orphaned; and whatever the launcher
//! does after its command ends (removing the clone it prepared) never ran.
//!
//! While a [`Forwarding`] guard is alive, `SIGHUP`, `SIGINT` and `SIGTERM`
//! sent to this process are re-sent to the command instead, and the launcher
//! keeps waiting for it. The command therefore stops the way it would have
//! stopped had it been signalled directly, its status is reported, and the
//! launcher's own clean-up runs.
//!
//! A signal is not re-sent when the command received it itself — when the
//! command is in the process group the signal was sent to — because a
//! second copy turns one request into two (one Ctrl-C into two, enough for an
//! interactive agent to exit; a `SIGTERM` into a second one that cuts its
//! clean-up short). The handler can tell that in two cases:
//!
//! - a signal the **kernel** generated (`si_code == SI_KERNEL`: Ctrl-C,
//!   Ctrl-\) went to the terminal's foreground process group, which this
//!   launcher is in (it received it): the command received it too unless it
//!   has left this launcher's process group (this launch keeps the caller's
//!   group; an agent may move itself to another), in which case it is
//!   re-sent. A terminal **hangup** is the exception: the kernel sends its
//!   `SIGHUP` to the session leader alone (`tty_signal_session_leader`), so a
//!   launcher that leads its session — started directly as a terminal's or a
//!   multiplexer pane's command — always re-sends it, with the `SIGCONT` the
//!   kernel pairs it with; the command did not receive it;
//! - a signal marked as one of a stop sent to **every process of a tree**
//!   individually (`si_code == SI_QUEUE` with the value
//!   [`crate::walk::TREE_SIGNAL`]: the command supervisor's, or a
//!   launcher's stop of what a session left behind) reached the command from
//!   its sender as well.
//!
//! The rule is [`crate::walk::command_received_forwarded_signal`],
//! which `ah agent start` follows too when it waits for an agent it spawned.
//!
//! One sent with `kill(2)` (`si_code == SI_USER`) is re-sent: it may have been
//! addressed to this launcher's process group, but the kernel records nothing
//! that tells that apart from one addressed to its PID — which is how its
//! callers address it. See
//! <https://man7.org/linux/man-pages/man2/sigaction.2.html> ("The siginfo_t
//! argument to a SA_SIGINFO handler") and
//! <https://man7.org/linux/man-pages/man2/rt_sigqueueinfo.2.html>.
//!
//! A signal this launcher inherited ignored (`nohup`: `SIGHUP`) stays
//! ignored, for it and — through `fork` and `execve` — for the command.
//!
//! On **macOS** the kernel reports no origin for these signals (`si_code` is
//! 0 for a `kill(2)`, a Ctrl-C and a hangup alike, and `si_pid` is 0 for one
//! that was pending), so the rule there is
//! [`crate::walk::darwin_command_received_forwarded_signal`]: a stop the
//! command supervisor the launcher runs under wrote down for it before sending
//! it to the whole tree ([`crate::tree_stops`]; the record is named in
//! [`crate::tree_stops::TREE_STOP_RECORD_ENV`] and opened at
//! [`Forwarding::install`]) reached the command too, a `SIGINT` is
//! the terminal's Ctrl-C (not re-sent to a command in this group), and a
//! `SIGTERM` or `SIGHUP` is re-sent. Darwin sends a hangup to the session
//! leader alone and pairs no `SIGCONT` with it, so none is re-sent. macOS has
//! no `PR_SET_PDEATHSIG` either: [`run_as_stand_in`] starts a watchdog
//! process instead (see `parent_death`).
//!
//! The first signal the launcher received while forwarding — passed on or
//! not — is kept for it ([`termination_signal_received_while_forwarding`]):
//! a launcher that reports how its session ended needs to know that it was
//! told to stop, and the command's status alone does not say so (an agent
//! that traps `SIGTERM` exits with a code of its own). So is the set of every
//! one it received ([`termination_signals_received_while_forwarding`]): a
//! later stop can matter more than the first, as a session stop's `SIGTERM`
//! after a Ctrl-C the command survived.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use nix::libc;
use std::os::unix::process::ExitStatusExt as _;

/// The signals a launcher passes on.
const FORWARDED: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// The command's PID, once known. `0` before (and after) a launch.
static TARGET: AtomicI32 = AtomicI32::new(0);
/// A signal that arrived before the command's PID was known.
static PENDING: AtomicI32 = AtomicI32::new(0);
/// The first forwarded signal the launcher received since the latest
/// [`Forwarding::install`]; `0` for none. Kept after the guard is dropped.
static RECEIVED: AtomicI32 = AtomicI32::new(0);
/// Every forwarded signal the launcher received since the latest
/// [`Forwarding::install`], as the bit `1 << signal` (each of [`FORWARDED`]
/// is below 32); `0` for none. Kept after the guard is dropped. 32 bits, not
/// 64: an `AtomicU32` is lock-free, and so async-signal-safe, on every
/// target this runs on.
static RECEIVED_ALL: AtomicU32 = AtomicU32::new(0);
/// The launcher that installed the handlers.
static LAUNCHER: AtomicI32 = AtomicI32::new(0);
/// Whether that launcher leads its session (`getsid(0) == getpid()`), decided
/// once at [`Forwarding::install`]: a process cannot stop being a session
/// leader, and the handler then needs no syscall beyond POSIX's
/// async-signal-safe set to know it.
static SESSION_LEADER: AtomicBool = AtomicBool::new(false);
/// The tree-wide stops the command supervisor wrote down
/// ([`crate::tree_stops`]), opened at [`Forwarding::install`] (a handler
/// cannot read the environment). macOS only: Linux reads the queued signal's
/// mark.
#[cfg(target_os = "macos")]
static TREE_STOPS: crate::tree_stops::TreeStops = crate::tree_stops::TreeStops::new();

extern "C" fn forward(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // Async-signal-safe only: atomics, getpid, kill, signal, raise.
    // SAFETY: plain syscalls with integer arguments; `info` is the kernel's.
    unsafe {
        if libc::getpid() != LAUNCHER.load(Ordering::SeqCst) {
            // The forked child, between `fork` and its `exec`, still runs
            // this handler (and its copy of TARGET is 0): take the default
            // action, as it would have without one.
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
            return;
        }
        let _ = RECEIVED.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
        RECEIVED_ALL.fetch_or(signal_bit(signal), Ordering::SeqCst);
        let target = TARGET.load(Ordering::SeqCst);
        if target <= 0 {
            // Still launching: hand it to the command as soon as it exists.
            PENDING.store(signal, Ordering::SeqCst);
            return;
        }
        let session_leader = SESSION_LEADER.load(Ordering::SeqCst);
        if !info.is_null()
            && command_received(
                signal,
                &*info,
                libc::getpgid(target),
                libc::getpgrp(),
                session_leader,
            )
        {
            return;
        }
        libc::kill(target, signal);
        #[cfg(target_os = "linux")]
        if !info.is_null() && is_terminal_hangup(signal, &*info) && session_leader {
            // The kernel pairs a hangup's SIGHUP with SIGCONT, to the session
            // leader alone; pass that on too, so a command stopped with its
            // group (Ctrl-Z with no job-control shell) wakes up to handle the
            // hangup rather than leaving the launcher waiting on it forever.
            libc::kill(target, libc::SIGCONT);
        }
    }
}

/// Whether the command — in process group `command_group` (`-1` once gone),
/// with this launcher in `own_group` and leading its session when
/// `session_leader` — received the signal `signal`/`info` describes itself
/// (see the module documentation). Async-signal-safe.
#[cfg(target_os = "linux")]
fn command_received(
    signal: libc::c_int,
    info: &libc::siginfo_t,
    command_group: i32,
    own_group: i32,
    session_leader: bool,
) -> bool {
    let si_value = if info.si_code == libc::SI_QUEUE {
        // SAFETY: a queued signal's `si_value` is set by its sender.
        unsafe { info.si_value() }.sival_ptr as usize
    } else {
        0
    };
    crate::walk::command_received_forwarded_signal(
        signal,
        info.si_code,
        si_value,
        command_group,
        own_group,
        session_leader,
    )
}

/// [`command_received`] on macOS, where only the supervisor's record of its
/// tree-wide stops and the process groups tell anything (see the module
/// documentation); `info` says nothing that can be relied on.
/// `session_leader` does not matter there: Darwin sends a hangup to the
/// session leader alone, so it is re-sent either way. Async-signal-safe.
#[cfg(target_os = "macos")]
fn command_received(
    signal: libc::c_int,
    _info: &libc::siginfo_t,
    command_group: i32,
    own_group: i32,
    _session_leader: bool,
) -> bool {
    crate::walk::darwin_command_received_forwarded_signal(
        signal,
        TREE_STOPS.take(signal),
        command_group,
        own_group,
    )
}

/// Whether `signal`/`info` is the kernel's terminal hangup.
#[cfg(target_os = "linux")]
fn is_terminal_hangup(signal: libc::c_int, info: &libc::siginfo_t) -> bool {
    signal == libc::SIGHUP && info.si_code == libc::SI_KERNEL
}

/// The first `SIGHUP`, `SIGINT` or `SIGTERM` this process received while its
/// latest [`Forwarding`] was installed, whether it was passed on to the
/// command or the command had received it itself; `None` when none arrived.
/// It is kept after the forwarding is removed, until the next one is
/// installed, so a launcher asks once its command has been reaped.
pub fn termination_signal_received_while_forwarding() -> Option<libc::c_int> {
    match RECEIVED.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

/// Every `SIGHUP`, `SIGINT` and `SIGTERM` this process received while its
/// latest [`Forwarding`] was installed, in the order of [`FORWARDED`], each
/// once however often it arrived; empty when none arrived. Kept like
/// [`termination_signal_received_while_forwarding`], which names the first.
pub fn termination_signals_received_while_forwarding() -> Vec<libc::c_int> {
    let received = RECEIVED_ALL.load(Ordering::SeqCst);
    FORWARDED
        .into_iter()
        .filter(|&signal| received & signal_bit(signal) != 0)
        .collect()
}

/// The bit of [`RECEIVED_ALL`] that stands for `signal`, one of
/// [`FORWARDED`]. Async-signal-safe.
const fn signal_bit(signal: libc::c_int) -> u32 {
    1 << (signal as u32 & 31)
}

/// Re-sends [`FORWARDED`] signals to the command while alive; restores the
/// previous dispositions when dropped.
pub struct Forwarding {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl Forwarding {
    /// Install the handlers. Done **before** the command is forked, so no
    /// signal between the fork and [`Self::target`] is lost: it is held and
    /// delivered once the command's PID is known.
    ///
    /// The record of the tree-wide stops of the command supervisor this
    /// process runs under is named in the environment
    /// ([`crate::tree_stops::tree_stop_record`]); a launcher that already took
    /// it out of its environment names it with [`Self::install_under`].
    pub fn install() -> std::io::Result<Self> {
        Self::install_under(crate::tree_stops::tree_stop_record().as_deref())
    }

    /// [`Self::install`], under the command supervisor whose record of its
    /// tree-wide stops is `tree_stops` (`None` for none). Linux reads that
    /// from the signal itself (a queued signal's mark), so only macOS uses it.
    /// A record that cannot be opened is not used: every stop is then passed
    /// on, as with none.
    pub fn install_under(tree_stops: Option<&std::path::Path>) -> std::io::Result<Self> {
        #[cfg(not(target_os = "macos"))]
        let _ = tree_stops;
        TARGET.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        RECEIVED.store(0, Ordering::SeqCst);
        RECEIVED_ALL.store(0, Ordering::SeqCst);
        LAUNCHER.store(std::process::id() as i32, Ordering::SeqCst);
        // SAFETY: plain syscalls with no arguments that can fail here.
        SESSION_LEADER.store(
            unsafe { libc::getsid(0) == libc::getpid() },
            Ordering::SeqCst,
        );
        #[cfg(target_os = "macos")]
        if TREE_STOPS.open(tree_stops).is_err() {
            let _ = TREE_STOPS.open(None);
        }
        let mut previous = Vec::with_capacity(FORWARDED.len());
        for signal in FORWARDED {
            // SAFETY: a zeroed sigaction is a valid starting point; the
            // handler only uses async-signal-safe calls. SA_RESTART keeps the
            // launcher's blocking `waitpid` from failing with EINTR.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 {
                    let error = std::io::Error::last_os_error();
                    drop(Self { previous });
                    return Err(error);
                }
                if old.sa_sigaction == libc::SIG_IGN {
                    // Ignored it stays, and the command inherits it so.
                    continue;
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = forward as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    let error = std::io::Error::last_os_error();
                    drop(Self { previous });
                    return Err(error);
                }
                previous.push((signal, old));
            }
        }
        Ok(Self { previous })
    }

    /// The command is `pid`: forward to it from now on, starting with any
    /// signal that arrived while it was being launched.
    pub fn target(&self, pid: libc::pid_t) {
        TARGET.store(pid, Ordering::SeqCst);
        let pending = PENDING.swap(0, Ordering::SeqCst);
        if pending != 0 {
            // SAFETY: plain syscall on our own child.
            unsafe { libc::kill(pid, pending) };
        }
    }
}

/// Run `command` as this process's stand-in and wait for it: termination
/// signals sent to this process reach it ([`Forwarding`]), and it is killed
/// if this process dies, so a launcher stopped or killed by PID never leaves
/// its command running on its own. The command keeps this process's session,
/// process group and terminal.
///
/// Blocking. On Linux the command dies with this process through
/// `PR_SET_PDEATHSIG(SIGKILL)`, which belongs to the forking **thread**
/// (`prctl(2)`), so call this on a thread that lives until it returns (for
/// Tokio, `spawn_blocking`), never hand the child to another thread.
/// See <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
/// macOS has no parent-death signal: a watchdog process kills the command
/// when this process dies (see `parent_death`), and is reaped before this
/// returns.
///
/// The record of the command supervisor this process runs under is named in
/// the environment; see [`run_as_stand_in_under`]. The command is not handed
/// it ([`crate::tree_stops::TREE_STOP_RECORD_ENV`] is removed from its
/// environment): a stop recorded for this launcher is not the command's.
pub fn run_as_stand_in(
    command: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    let tree_stops = crate::tree_stops::tree_stop_record();
    command.env_remove(crate::tree_stops::TREE_STOP_RECORD_ENV);
    run_as_stand_in_under(command, tree_stops.as_deref())
}

/// [`run_as_stand_in`] under the command supervisor whose record of its
/// tree-wide stops is `tree_stops` ([`Forwarding::install_under`]): for a
/// launcher that read it before it took it out of its environment, so that
/// the agent does not inherit it.
pub fn run_as_stand_in_under(
    command: &mut std::process::Command,
    tree_stops: Option<&std::path::Path>,
) -> std::io::Result<std::process::ExitStatus> {
    let forwarding = Forwarding::install_under(tree_stops)?;
    #[cfg(target_os = "linux")]
    die_with_launcher(command);
    #[cfg(target_os = "macos")]
    let watchdog = parent_death::Watchdog::start(command)?;
    let spawned = command.spawn();
    // The command has its copies of the handshake's ends (or never will):
    // drop ours, so the watchdog also sees the end of a launch that failed.
    #[cfg(target_os = "macos")]
    let watchdog = watchdog.spawned();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            #[cfg(target_os = "macos")]
            watchdog.reap();
            return Err(error);
        }
    };
    forwarding.target(child.id() as libc::pid_t);
    let status = child.wait();
    #[cfg(target_os = "macos")]
    watchdog.reap();
    drop(forwarding);
    status
}

/// Make `command` die with this process (`PR_SET_PDEATHSIG(SIGKILL)`, set in
/// the child between `fork` and `exec`).
#[cfg(target_os = "linux")]
fn die_with_launcher(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: getpid has no preconditions.
    let launcher = unsafe { libc::getpid() };
    // SAFETY: the hook makes only async-signal-safe syscalls, in the child
    // between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The launcher died before the signal was armed: it will never
            // come, so go the way it would have sent us.
            if libc::getppid() != launcher {
                libc::_exit(137);
            }
            Ok(())
        });
    }
}

/// The exit code a launcher reports for its command's `status`, as a shell
/// would: the command's own code, or `128 + N` when signal `N` ended it.
pub fn stand_in_exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        for (signal, old) in &self.previous {
            // SAFETY: restoring the disposition sigaction returned.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
        TARGET.store(0, Ordering::SeqCst);
        // A signal held for a command that never started is dropped, not
        // re-raised: the launch has failed, and the launcher is about to
        // report that and clean up — dying here would skip the clean-up.
        PENDING.store(0, Ordering::SeqCst);
        // The handlers that read the record are gone.
        #[cfg(target_os = "macos")]
        TREE_STOPS.close();
    }
}

/// macOS's stand-in for `PR_SET_PDEATHSIG`: a **watchdog**, a process forked
/// from the launcher (no `exec`), that waits on a `kqueue` for the launcher's
/// exit and the command's (`EVFILT_PROC` / `NOTE_EXIT`, which watches any
/// process the caller may signal, not only a child), and kills the command
/// with `SIGKILL` if the launcher exits first. It exits as soon as either
/// does, so it never outlives the command by more than that, and the launcher
/// reaps it once it has reaped the command.
/// See <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/kqueue.2.html>.
///
/// A handshake leaves no window in which a dead launcher goes unnoticed: the
/// command, between `fork` and `exec`, writes its pid to the watchdog and
/// waits for the watchdog's reply, which comes once both exits are watched.
/// When no reply comes (the watchdog is gone) and the launcher is gone too,
/// the command exits with 137 instead of running on its own, as on Linux; a
/// live launcher's command runs unwatched rather than not at all.
///
/// The watchdog shares the launcher's process group, so it ignores the stops
/// sent to that group and to the terminal (it ends with the command anyway),
/// and it shows in `ps` with the launcher's command line.
#[cfg(target_os = "macos")]
mod parent_death {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
    use std::os::unix::process::CommandExt as _;

    use nix::libc;

    /// The signals the watchdog ignores: stops and job control a launcher's
    /// group or terminal receives, and a write to a pipe nobody reads.
    const IGNORED: [libc::c_int; 8] = [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGTERM,
        libc::SIGQUIT,
        libc::SIGTSTP,
        libc::SIGTTIN,
        libc::SIGTTOU,
        libc::SIGPIPE,
    ];

    /// The exit code of a command whose launcher died before it could be
    /// watched: what `SIGKILL` would have left (`128 + 9`).
    const LAUNCHER_GONE: libc::c_int = 137;

    /// A started watchdog. Dropping it (after the command was reaped, or
    /// after a spawn that failed) waits for it to exit.
    pub(super) struct Watchdog {
        pid: libc::pid_t,
        /// The launcher's ends of the handshake (the command's pid to the
        /// watchdog; its reply), kept until the command is spawned.
        handshake: Option<(OwnedFd, OwnedFd)>,
    }

    impl Watchdog {
        /// Fork the watchdog and arm `command`'s side of the handshake. Call
        /// right before spawning `command`, then [`Self::spawned`].
        pub(super) fn start(command: &mut std::process::Command) -> std::io::Result<Self> {
            // SAFETY: getpid has no preconditions.
            let launcher = unsafe { libc::getpid() };
            let (pid_read, pid_write) = cloexec_pipe()?;
            let (ack_read, ack_write) = cloexec_pipe()?;
            // Every signal is blocked across the fork, so the watchdog sets
            // its dispositions before any arrives; it would otherwise run the
            // launcher's handlers, the forwarding's among them, which would
            // kill it.
            // SAFETY: sigset_t is plain data; the masks are this thread's.
            let pid = unsafe {
                let mut all: libc::sigset_t = std::mem::zeroed();
                let mut previous: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&mut all);
                libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut previous);
                let pid = libc::fork();
                if pid == 0 {
                    watch(
                        launcher,
                        [pid_read.as_raw_fd(), ack_write.as_raw_fd()],
                        [pid_write.as_raw_fd(), ack_read.as_raw_fd()],
                        &previous,
                    );
                }
                libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
                pid
            };
            if pid < 0 {
                return Err(std::io::Error::last_os_error());
            }
            drop((pid_read, ack_write));
            let (to_watchdog, from_watchdog) = (pid_write.as_raw_fd(), ack_read.as_raw_fd());
            // SAFETY: the hook makes only async-signal-safe syscalls, in the
            // child between fork and exec; both descriptors are open until
            // `spawned`, which runs after the spawn.
            unsafe {
                command.pre_exec(move || {
                    handshake(launcher, to_watchdog, from_watchdog);
                    Ok(())
                });
            }
            Ok(Self {
                pid,
                handshake: Some((pid_write, ack_read)),
            })
        }

        /// The command is spawned (or failed to be): close the launcher's
        /// ends of the handshake, so a watchdog whose command never started
        /// reads the end of the pipe and exits.
        pub(super) fn spawned(mut self) -> Self {
            self.handshake = None;
            self
        }

        /// Wait for the watchdog to exit.
        pub(super) fn reap(self) {
            drop(self);
        }
    }

    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.handshake = None;
            loop {
                let mut status = 0;
                // SAFETY: waiting for our own child.
                let waited = unsafe { libc::waitpid(self.pid, &mut status, 0) };
                // ECHILD: somebody else reaped it; nothing to wait for.
                if waited != -1 || errno() != libc::EINTR {
                    break;
                }
            }
        }
    }

    fn errno() -> libc::c_int {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    /// A pipe whose ends are closed on `exec`: the command and the watchdog
    /// use them only before it (the watchdog never execs).
    fn cloexec_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
        let mut fds: [RawFd; 2] = [-1; 2];
        // SAFETY: a two-element buffer, as pipe(2) takes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe(2) returned two fresh descriptors, owned from here.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&read, &write] {
            // SAFETY: plain fcntl on a descriptor we own.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok((read, write))
    }

    /// The command's side, between `fork` and `exec`: send the watchdog its
    /// pid and wait until it is watched. Async-signal-safe.
    unsafe fn handshake(launcher: libc::pid_t, to_watchdog: RawFd, from_watchdog: RawFd) {
        // SAFETY (whole body): plain syscalls on descriptors the launcher
        // keeps open until the spawn returns, and on buffers on this stack.
        unsafe {
            let pid = libc::getpid().to_ne_bytes();
            // A watchdog that is gone would make the write raise SIGPIPE.
            let previous = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            // Four bytes to a pipe are written whole (below PIPE_BUF).
            while libc::write(to_watchdog, pid.as_ptr().cast(), pid.len()) < 0
                && errno() == libc::EINTR
            {}
            libc::signal(libc::SIGPIPE, previous);
            let mut reply = 0u8;
            let read = loop {
                let read = libc::read(from_watchdog, (&mut reply as *mut u8).cast(), 1);
                if read >= 0 || errno() != libc::EINTR {
                    break read;
                }
            };
            if read != 1 && libc::getppid() != launcher {
                libc::_exit(LAUNCHER_GONE);
            }
        }
    }

    /// A `kevent` that registers `filter` on `ident` (`fflags` for it).
    fn change(ident: usize, filter: i16, fflags: u32) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    /// Register `event` on `queue`; whether it took.
    unsafe fn register(queue: RawFd, event: &libc::kevent) -> bool {
        // SAFETY: one change, no events out.
        unsafe { libc::kevent(queue, event, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0 }
    }

    /// The watchdog's whole life, in the forked child. Async-signal-safe
    /// only (it is a fork of a multithreaded process): no allocation, no
    /// locks; it ends with `_exit`.
    ///
    /// `pid_read` and `ack_write` are the watchdog's ends of the handshake
    /// (the command's pid, the reply); `launchers` are the launcher's, which
    /// it closes, or it would never read the end of the pid pipe.
    unsafe fn watch(
        launcher: libc::pid_t,
        [pid_read, ack_write]: [RawFd; 2],
        launchers: [RawFd; 2],
        mask: &libc::sigset_t,
    ) -> ! {
        // SAFETY (whole body): plain syscalls on this process's own state
        // and on buffers on this stack.
        unsafe {
            for fd in launchers {
                libc::close(fd);
            }
            // Darwin numbers its signals below 32 (`NSIG`, <sys/signal.h>).
            for signal in 1..32 {
                if signal != libc::SIGKILL && signal != libc::SIGSTOP {
                    libc::signal(signal, libc::SIG_DFL);
                }
            }
            for signal in IGNORED {
                libc::signal(signal, libc::SIG_IGN);
            }
            libc::pthread_sigmask(libc::SIG_SETMASK, mask, std::ptr::null_mut());

            let queue = libc::kqueue();
            // A launcher gone already (ESRCH, a zombie included) may have
            // spawned a command, which then waits in the handshake: this
            // exits without a reply, and the command, finding its launcher
            // gone, exits too. Once this process is re-parented the
            // launcher's pid may name another process, which the
            // registration would watch instead: hence the parent check
            // after it, while a launcher alive then is watched for good.
            if queue < 0
                || !register(
                    queue,
                    &change(launcher as usize, libc::EVFILT_PROC, libc::NOTE_EXIT),
                )
                || libc::getppid() != launcher
                || !register(queue, &change(pid_read as usize, libc::EVFILT_READ, 0))
            {
                libc::_exit(0);
            }
            let mut command: libc::pid_t = 0;
            loop {
                let mut event: libc::kevent = std::mem::zeroed();
                let events =
                    libc::kevent(queue, std::ptr::null(), 0, &mut event, 1, std::ptr::null());
                if events == 0 || (events < 0 && errno() == libc::EINTR) {
                    continue;
                }
                if events < 0 {
                    libc::_exit(1);
                }
                match event.filter {
                    libc::EVFILT_PROC if event.ident == launcher as usize => {
                        // The launcher died first. A command still in the
                        // handshake (pid not read yet) sees the reply's pipe
                        // close as this exits, and exits itself.
                        if command > 0 {
                            libc::kill(command, libc::SIGKILL);
                        }
                        libc::_exit(0);
                    }
                    // The command exited: the launcher reaps it.
                    libc::EVFILT_PROC => libc::_exit(0),
                    libc::EVFILT_READ if command == 0 => {
                        let mut pid = [0u8; 4];
                        if libc::read(pid_read, pid.as_mut_ptr().cast(), pid.len()) != 4 {
                            // The end of the pipe: no command was spawned.
                            libc::_exit(0);
                        }
                        command = libc::pid_t::from_ne_bytes(pid);
                        if !register(
                            queue,
                            &change(command as usize, libc::EVFILT_PROC, libc::NOTE_EXIT),
                        ) {
                            // It is gone already.
                            libc::_exit(0);
                        }
                        // Closing the descriptor removes its filter.
                        libc::close(pid_read);
                        let reply = 1u8;
                        libc::write(ack_write, (&reply as *const u8).cast(), 1);
                        libc::close(ack_write);
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg(target_pointer_width = "64")]
mod tests {
    //! The handler is exercised for real: this test process installs the
    //! forwarding (nextest runs each test in a process of its own) and queues
    //! the signals to itself — `rt_tgsigqueueinfo(2)` lets a thread give a
    //! signal it sends itself any `si_code`, `SI_KERNEL` included — and a
    //! child shell counts what is passed on.
    //!
    //! Darwin has no queued signals and reports no origin, so its tests send
    //! plain `kill(2)`s, from this process or from a child standing in for
    //! the command supervisor, and a re-run of this test binary stands in
    //! for a launcher killed with `SIGKILL`.

    use super::*;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    /// A `siginfo_t` as `rt_sigqueueinfo` takes it: header, `si_pid`,
    /// `si_uid`, `si_value` (64-bit layout).
    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct Queued {
        signo: libc::c_int,
        errno: libc::c_int,
        code: libc::c_int,
        pad: libc::c_int,
        pid: libc::pid_t,
        uid: libc::uid_t,
        value: usize,
        rest: [u8; 96],
    }

    #[cfg(target_os = "linux")]
    fn queue_to_self(signal: libc::c_int, code: libc::c_int, value: usize) {
        let mut info = Queued {
            signo: signal,
            errno: 0,
            code,
            pad: 0,
            // SAFETY: plain syscalls.
            pid: unsafe { libc::getpid() },
            uid: unsafe { libc::getuid() },
            value,
            rest: [0; 96],
        };
        // SAFETY: a siginfo-sized buffer, sent to the calling thread (the
        // kernel lets a thread forge `si_code` only for itself).
        let sent = unsafe {
            libc::syscall(
                libc::SYS_rt_tgsigqueueinfo,
                libc::getpid(),
                libc::gettid(),
                signal,
                &mut info as *mut Queued,
            )
        };
        assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
    }

    #[cfg(target_os = "linux")]
    fn received(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path).unwrap_or_default().lines().count()
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(300));
    }

    /// A child, killed and reaped when dropped (also when an assertion
    /// fails: the counting shells loop forever).
    struct Owned(std::process::Child);

    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Gives `signal` its default disposition for the guard's life, then
    /// restores the inherited one. The forwarding leaves an ignored signal
    /// ignored (see `an_ignored_signal_stays_ignored`), and a test process can
    /// inherit SIGINT ignored (a non-interactive shell's `cmd &`) or SIGHUP
    /// ignored (`nohup`); a test of forwarding that signal sets the
    /// precondition it relies on. Only under `serial(process_state)`.
    struct DefaultDisposition(libc::c_int, libc::sigaction);

    impl DefaultDisposition {
        fn set(signal: libc::c_int) -> Self {
            // SAFETY: an all-zero sigaction is valid; plain syscalls on this
            // test's own process.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                libc::sigemptyset(&mut action.sa_mask);
                let mut previous: libc::sigaction = std::mem::zeroed();
                assert_eq!(libc::sigaction(signal, &action, &mut previous), 0);
                Self(signal, previous)
            }
        }
    }

    impl Drop for DefaultDisposition {
        fn drop(&mut self) {
            // SAFETY: restoring what sigaction returned.
            unsafe { libc::sigaction(self.0, &self.1, std::ptr::null_mut()) };
        }
    }

    /// A child shell that appends a line per SIGTERM; in this process's
    /// group, or (with `own_group`) in one of its own.
    #[cfg(target_os = "linux")]
    fn counter(path: &std::path::Path, own_group: bool) -> Owned {
        let ready = path.with_extension("ready");
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!(
                "trap 'echo TERM >> {count}' TERM; touch {ready}; while :; do sleep 0.02; done",
                count = path.display(),
                ready = ready.display()
            ),
        ]);
        if own_group {
            command.process_group(0);
        }
        let child = Owned(command.spawn().expect("spawn the counting shell"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the counting shell did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        child
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(process_state)]
    fn only_a_signal_the_command_did_not_receive_itself_is_forwarded() {
        let _sigterm = DefaultDisposition::set(libc::SIGTERM);
        assert_eq!(
            std::mem::size_of::<Queued>(),
            std::mem::size_of::<libc::siginfo_t>()
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let same = dir.path().join("same-group");
        let other = dir.path().join("other-group");
        let in_group = counter(&same, false);
        let elsewhere = counter(&other, true);
        let forwarding = Forwarding::install().expect("install");
        forwarding.target(in_group.0.id() as libc::pid_t);

        // kill(2): addressed to this launcher, as far as anybody can tell.
        // SAFETY: plain syscall to this process; the handler is installed.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        settle();
        assert_eq!(received(&same), 1, "a kill(2) is forwarded");

        // The terminal's: the command, in this group, received it too.
        queue_to_self(libc::SIGTERM, libc::SI_KERNEL, 0);
        settle();
        assert_eq!(
            received(&same),
            1,
            "a kernel signal to this group is not forwarded again"
        );

        // A tree-wide stop sent it the command as well.
        queue_to_self(libc::SIGTERM, libc::SI_QUEUE, crate::walk::TREE_SIGNAL);
        settle();
        assert_eq!(
            received(&same),
            1,
            "a tree-wide stop is not forwarded again"
        );

        // Any other queued signal is forwarded.
        queue_to_self(libc::SIGTERM, libc::SI_QUEUE, 7);
        settle();
        assert_eq!(received(&same), 2, "an unmarked queued signal is forwarded");

        // A command outside this group did not receive the terminal's.
        forwarding.target(elsewhere.0.id() as libc::pid_t);
        queue_to_self(libc::SIGTERM, libc::SI_KERNEL, 0);
        settle();
        assert_eq!(
            received(&other),
            1,
            "a kernel signal reaches a command outside the group"
        );

        drop(forwarding);
    }

    /// The first signal the launcher receives while forwarding is kept for it
    /// — one the command received itself (and so was not passed on) as much
    /// as one that was passed on — after the forwarding is removed, and
    /// forgotten when the next forwarding is installed; so is the set of
    /// every signal it received. A launcher that
    /// settles its session's row reads `stopped` from it, because the
    /// command's own status does not say it was told to stop.
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(process_state)]
    fn the_first_signal_received_while_forwarding_is_kept() {
        let _sigint = DefaultDisposition::set(libc::SIGINT);
        let _sigterm = DefaultDisposition::set(libc::SIGTERM);
        let dir = tempfile::tempdir().expect("temp dir");
        let count = dir.path().join("terms");
        let command = counter(&count, false);
        let forwarding = Forwarding::install().expect("install");
        forwarding.target(command.0.id() as libc::pid_t);
        assert_eq!(
            termination_signal_received_while_forwarding(),
            None,
            "nothing received yet"
        );

        // The terminal's Ctrl-C: the command in this group had it too, so it
        // is not passed on, but the launcher was still told to stop.
        queue_to_self(libc::SIGINT, libc::SI_KERNEL, 0);
        settle();
        assert_eq!(
            termination_signal_received_while_forwarding(),
            Some(libc::SIGINT)
        );
        // SAFETY: plain syscall to this process; the handler is installed.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        settle();
        assert_eq!(received(&count), 1, "the kill(2) was passed on");
        assert_eq!(
            termination_signal_received_while_forwarding(),
            Some(libc::SIGINT),
            "the first one is kept"
        );
        assert_eq!(
            termination_signals_received_while_forwarding(),
            vec![libc::SIGINT, libc::SIGTERM],
            "and every one received"
        );

        drop(forwarding);
        assert_eq!(
            termination_signal_received_while_forwarding(),
            Some(libc::SIGINT),
            "kept once the forwarding is removed"
        );
        let next = Forwarding::install().expect("install again");
        assert_eq!(
            termination_signal_received_while_forwarding(),
            None,
            "a new forwarding starts with nothing received"
        );
        assert!(
            termination_signals_received_while_forwarding().is_empty(),
            "a new forwarding starts with nothing received"
        );
        drop(next);
    }

    /// Through the real handler: a launcher that leads its session passes a
    /// terminal hangup on to a command in its own group, followed by the
    /// SIGCONT the kernel pairs it with.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(process_state)]
    fn a_session_leader_forwards_a_hangup_and_its_sigcont() {
        let _sighup = DefaultDisposition::set(libc::SIGHUP);
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("signals");
        let ready = log.with_extension("ready");
        let child = Owned(
            std::process::Command::new("sh")
                .args([
                    "-c",
                    &format!(
                        "trap 'echo HUP >> {log}' HUP; trap 'echo CONT >> {log}' CONT; \
                         touch {ready}; while :; do sleep 0.02; done",
                        log = log.display(),
                        ready = ready.display()
                    ),
                ])
                .spawn()
                .expect("spawn the recording shell"),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the recording shell did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let forwarding = Forwarding::install().expect("install");
        // This test process does not lead a session; the handler reads the
        // flag install() decided, so the session-leader case is set directly.
        SESSION_LEADER.store(true, Ordering::SeqCst);
        forwarding.target(child.0.id() as libc::pid_t);
        queue_to_self(libc::SIGHUP, libc::SI_KERNEL, 0);
        settle();
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            seen.lines().collect::<Vec<_>>(),
            vec!["HUP", "CONT"],
            "the hangup and its SIGCONT are passed on once each: {seen:?}"
        );
        drop(forwarding);
        SESSION_LEADER.store(false, Ordering::SeqCst);
    }

    /// Through the real handler: the SIGCONT goes with a terminal hangup
    /// alone. A launcher that leads its session passes a `SIGTERM`, and a
    /// `SIGHUP` sent with `kill(2)` rather than by the terminal, on by
    /// themselves — a SIGCONT after them would wake a command that was
    /// stopped on purpose (a paused session).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(process_state)]
    fn a_session_leader_pairs_a_sigcont_with_a_terminal_hangup_alone() {
        let _sighup = DefaultDisposition::set(libc::SIGHUP);
        let _sigterm = DefaultDisposition::set(libc::SIGTERM);
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("signals");
        let ready = log.with_extension("ready");
        let child = Owned(
            std::process::Command::new("sh")
                .args([
                    "-c",
                    &format!(
                        "trap 'echo HUP >> {log}' HUP; trap 'echo TERM >> {log}' TERM; \
                         trap 'echo CONT >> {log}' CONT; touch {ready}; \
                         while :; do sleep 0.02; done",
                        log = log.display(),
                        ready = ready.display()
                    ),
                ])
                .spawn()
                .expect("spawn the recording shell"),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the recording shell did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let forwarding = Forwarding::install().expect("install");
        // As above: the session-leader case is set directly.
        SESSION_LEADER.store(true, Ordering::SeqCst);
        forwarding.target(child.0.id() as libc::pid_t);
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: plain syscall to this process; the handler is installed.
            unsafe { libc::kill(libc::getpid(), signal) };
            settle();
        }
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            seen.lines().collect::<Vec<_>>(),
            vec!["TERM", "HUP"],
            "each is passed on once, with no SIGCONT: {seen:?}"
        );
        drop(forwarding);
        SESSION_LEADER.store(false, Ordering::SeqCst);
    }

    #[cfg(target_os = "linux")]
    fn kernel_info(signal: libc::c_int) -> libc::siginfo_t {
        // SAFETY: an all-zero siginfo_t is valid; only the header is read.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        info.si_signo = signal;
        info.si_code = libc::SI_KERNEL;
        info
    }

    /// A terminal hangup is sent to the session leader alone, so a launcher
    /// that leads its session forwards it even to a command in its own group;
    /// Ctrl-C and Ctrl-\ reach the whole foreground group and are not
    /// forwarded again, session leader or not.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_hangup_to_a_session_leading_launcher_is_forwarded() {
        let group = 4242;
        assert!(
            !command_received(libc::SIGHUP, &kernel_info(libc::SIGHUP), group, group, true),
            "the session leader alone received the hangup"
        );
        assert!(
            command_received(
                libc::SIGHUP,
                &kernel_info(libc::SIGHUP),
                group,
                group,
                false
            ),
            "a launcher that does not lead its session received it with its group"
        );
        for signal in [libc::SIGINT, libc::SIGQUIT] {
            assert!(
                command_received(signal, &kernel_info(signal), group, group, true),
                "the terminal sends {signal} to the whole foreground group"
            );
        }
        assert!(
            !command_received(
                libc::SIGHUP,
                &kernel_info(libc::SIGHUP),
                group + 1,
                group,
                false
            ),
            "a command outside the group did not receive it"
        );
    }

    /// A launcher started under `nohup` keeps ignoring SIGHUP while it
    /// forwards the others.
    #[test]
    #[serial_test::serial(process_state)]
    fn an_ignored_signal_stays_ignored() {
        // SAFETY: plain syscalls on this test's own process.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        let forwarding = Forwarding::install().expect("install");
        let disposition = |signal| {
            // SAFETY: querying only.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut current);
                current.sa_sigaction
            }
        };
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        assert_ne!(
            disposition(libc::SIGTERM),
            libc::SIG_DFL,
            "SIGTERM is forwarded"
        );
        drop(forwarding);
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        assert_eq!(disposition(libc::SIGTERM), libc::SIG_DFL);
        // SAFETY: as above.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
    }

    /// A stand-in launcher stopped by PID (`kill(2)`, as a session stop sends
    /// it) passes the stop on to its command, waits for it, and reports the
    /// command's own exit code; a command ended by a signal reports
    /// `128 + N`. This is what lets `ah agent start` wait for its
    /// request-capture wrapper in the agent's place.
    #[test]
    #[serial_test::serial(process_state)]
    fn a_stand_in_passes_a_stop_on_and_reports_the_commands_code() {
        let _sigterm = DefaultDisposition::set(libc::SIGTERM);
        let dir = tempfile::tempdir().expect("temp dir");
        let ready = dir.path().join("ready");
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!(
                "trap 'exit 7' TERM; touch {ready}; while :; do sleep 0.02; done",
                ready = ready.display()
            ),
        ]);
        let waiter = std::thread::spawn(move || run_as_stand_in(&mut command));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "the command did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: a plain signal to this test's own process.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        let status = waiter.join().expect("the waiting thread").expect("run the command");
        assert_eq!(stand_in_exit_code(status), 7, "{status:?}");

        let killed = std::process::Command::new("sh")
            .args(["-c", "kill -KILL $$"])
            .status()
            .expect("run a command that kills itself");
        assert_eq!(stand_in_exit_code(killed), 128 + libc::SIGKILL);
    }

    /// A `siginfo_t` as Darwin delivers a `kill(2)`, a Ctrl-C or a hangup:
    /// `si_code` 0 and a sender's pid.
    #[cfg(target_os = "macos")]
    fn darwin_info(signal: libc::c_int, sender: libc::pid_t) -> libc::siginfo_t {
        // SAFETY: an all-zero siginfo_t is valid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        info.si_signo = signal;
        info.si_pid = sender;
        info
    }

    /// On macOS a stop the command supervisor wrote down for this launcher
    /// reached the command too, whoever `si_pid` names (Darwin reports 0 for
    /// one that was pending), and so does a `SIGINT` to a command in the
    /// launcher's group (the terminal's Ctrl-C); a `SIGTERM` or `SIGHUP` not
    /// written down is passed on, session leader or not, even one that names
    /// the supervisor as its sender. Each recorded stop accounts for one
    /// delivery.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_only_a_recorded_stop_and_a_ctrl_c_are_not_forwarded() {
        let (group, supervisor, other) = (4242, 777, 778);
        let record = crate::tree_stops::TreeStopRecord::new().expect("record");
        TREE_STOPS.open(Some(record.env().1)).expect("open the record");
        // SAFETY: plain syscall.
        let me = unsafe { libc::getpid() };
        for signal in FORWARDED {
            for (command_group, sender) in [(group, 0), (group + 1, other)] {
                record.note(me, signal).expect("note");
                assert!(
                    command_received(
                        signal,
                        &darwin_info(signal, sender),
                        command_group,
                        group,
                        false
                    ),
                    "the supervisor recorded {signal} for the command too"
                );
            }
        }
        assert!(
            command_received(
                libc::SIGINT,
                &darwin_info(libc::SIGINT, other),
                group,
                group,
                true
            ),
            "a Ctrl-C reached the command in the launcher's group"
        );
        assert!(
            !command_received(
                libc::SIGINT,
                &darwin_info(libc::SIGINT, other),
                group + 1,
                group,
                false
            ),
            "a command outside the group did not receive the Ctrl-C"
        );
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            for leader in [true, false] {
                for sender in [other, supervisor, 0] {
                    assert!(
                        !command_received(
                            signal,
                            &darwin_info(signal, sender),
                            group,
                            group,
                            leader
                        ),
                        "{signal} not written down (sender {sender}) is passed on"
                    );
                }
            }
        }
        TREE_STOPS.close();
        record.note(me, libc::SIGTERM).expect("note");
        assert!(
            !command_received(
                libc::SIGTERM,
                &darwin_info(libc::SIGTERM, supervisor),
                group,
                group,
                false
            ),
            "with no record, nothing is tree-wide"
        );
    }

    /// A launcher that took the record's name out of its environment names it
    /// to the forwarding itself; `install` reads it from the environment; a
    /// record that cannot be opened is not used; dropping the forwarding stops
    /// reading it.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_the_record_is_named_or_read_at_install() {
        let record = crate::tree_stops::TreeStopRecord::new().expect("record");
        // SAFETY: plain syscall.
        let me = unsafe { libc::getpid() };
        let recorded = || {
            record.note(me, libc::SIGTERM).expect("note");
            TREE_STOPS.take(libc::SIGTERM)
        };
        let forwarding = Forwarding::install_under(Some(record.env().1)).expect("install");
        assert!(recorded(), "the named record is read");
        drop(forwarding);
        assert!(!recorded(), "a dropped forwarding reads nothing");
        let forwarding = Forwarding::install_under(None).expect("install");
        assert!(!recorded(), "no record named");
        drop(forwarding);
        let forwarding =
            Forwarding::install_under(Some(std::path::Path::new("/nonexistent/ah-tree-stops")))
                .expect("install with a record that cannot be opened");
        assert!(!recorded(), "a record that cannot be opened is not used");
        drop(forwarding);
        // This test runs alone in its process (nextest), under
        // `serial(process_state)`.
        std::env::set_var(crate::tree_stops::TREE_STOP_RECORD_ENV, record.env().1);
        let forwarding = Forwarding::install().expect("install");
        assert!(recorded(), "install reads the record from the environment");
        drop(forwarding);
        std::env::remove_var(crate::tree_stops::TREE_STOP_RECORD_ENV);
    }

    /// A child shell that appends the name of each `SIGINT`, `SIGTERM` and
    /// `SIGHUP` it receives; in this process's group, or (with `own_group`)
    /// in one of its own.
    #[cfg(target_os = "macos")]
    fn recorder(path: &std::path::Path, own_group: bool) -> Owned {
        let ready = path.with_extension("ready");
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!(
                "for s in INT TERM HUP; do trap \"echo $s >> {log}\" $s; done; \
                 touch {ready}; while :; do sleep 0.02; done",
                log = path.display(),
                ready = ready.display()
            ),
        ]);
        if own_group {
            command.process_group(0);
        }
        let child = Owned(command.spawn().expect("spawn the recording shell"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the recording shell did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        child
    }

    #[cfg(target_os = "macos")]
    fn recorded(path: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Through the real handler on macOS: what the launcher is sent with
    /// `kill(2)` reaches the command once, except a `SIGINT` to a command in
    /// its group (read as the terminal's Ctrl-C, which the command had) and
    /// the supervisor's stop (which the supervisor sent the command too).
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_the_handler_forwards_what_the_command_did_not_receive() {
        let _sigint = DefaultDisposition::set(libc::SIGINT);
        let _sigterm = DefaultDisposition::set(libc::SIGTERM);
        let _sighup = DefaultDisposition::set(libc::SIGHUP);
        let dir = tempfile::tempdir().expect("temp dir");
        let same = dir.path().join("same-group");
        let other = dir.path().join("other-group");
        let in_group = recorder(&same, false);
        let elsewhere = recorder(&other, true);
        let forwarding = Forwarding::install().expect("install");
        forwarding.target(in_group.0.id() as libc::pid_t);
        let to_self = |signal| {
            // SAFETY: a plain signal to this process; the handler is installed.
            unsafe { libc::kill(libc::getpid(), signal) };
            settle();
        };

        to_self(libc::SIGINT);
        to_self(libc::SIGTERM);
        to_self(libc::SIGHUP);
        assert_eq!(
            recorded(&same),
            vec!["TERM", "HUP"],
            "SIGTERM and SIGHUP are passed on; the SIGINT is the group's Ctrl-C"
        );

        // The supervisor's stop: written down for this launcher, then sent by
        // a child standing in for the supervisor (the record, not the sender,
        // tells it).
        let record = crate::tree_stops::TreeStopRecord::new().expect("record");
        TREE_STOPS.open(Some(record.env().1)).expect("open the record");
        let send_from_a_child = |signal: &str| {
            let mut sender = std::process::Command::new("sh")
                .args(["-c", &format!("read go; kill -{signal} $PPID")])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("spawn the stand-in supervisor");
            {
                use std::io::Write as _;
                let mut stdin = sender.stdin.take().expect("its stdin");
                stdin.write_all(b"go\n").expect("tell it to send");
            }
            assert!(sender.wait().expect("the sender").success());
            settle();
        };
        // SAFETY: plain syscall.
        record.note(unsafe { libc::getpid() }, libc::SIGTERM).expect("note");
        send_from_a_child("TERM");
        assert_eq!(
            recorded(&same),
            vec!["TERM", "HUP"],
            "the supervisor's stop is not passed on a second time"
        );
        // A stop addressed to the launcher alone, after the tree's.
        send_from_a_child("TERM");
        assert_eq!(
            recorded(&same),
            vec!["TERM", "HUP", "TERM"],
            "a stop addressed to the launcher alone is passed on"
        );
        TREE_STOPS.close();

        forwarding.target(elsewhere.0.id() as libc::pid_t);
        to_self(libc::SIGINT);
        assert_eq!(
            recorded(&other),
            vec!["INT"],
            "a command outside the group did not have the Ctrl-C"
        );
        assert_eq!(
            termination_signals_received_while_forwarding(),
            vec![libc::SIGHUP, libc::SIGINT, libc::SIGTERM],
            "every signal received is kept, passed on or not"
        );
        drop(forwarding);
    }

    /// The test binary re-run as a launcher: the file its command writes its
    /// pid to (see `on_macos_the_command_dies_with_a_launcher_killed_outright`).
    #[cfg(target_os = "macos")]
    const LAUNCHER_ROLE_ENV: &str = "AH_FORWARD_SIGNALS_TEST_COMMAND_PID_FILE";

    /// On macOS, which has no parent-death signal, a stand-in's command does
    /// not outlive a launcher killed with `SIGKILL`: the watchdog kills it.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_the_command_dies_with_a_launcher_killed_outright() {
        if let Some(pid_file) = std::env::var_os(LAUNCHER_ROLE_ENV) {
            // The launcher: a command that ignores the stops and records its
            // pid once it runs.
            let pid_file = std::path::PathBuf::from(pid_file);
            let mut command = std::process::Command::new("sh");
            command.args([
                "-c",
                &format!(
                    "trap '' INT TERM HUP; echo $$ > {tmp}; mv {tmp} {pid}; \
                     while :; do sleep 0.05; done",
                    tmp = pid_file.with_extension("tmp").display(),
                    pid = pid_file.display()
                ),
            ]);
            let _ = run_as_stand_in(&mut command);
            std::process::exit(0);
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let pid_file = dir.path().join("command.pid");
        let mut launcher = Owned(
            std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args([
                    "--exact",
                    "forward_signals::tests::on_macos_the_command_dies_with_a_launcher_killed_outright",
                    "--nocapture",
                ])
                .env(LAUNCHER_ROLE_ENV, &pid_file)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("re-run this test as the launcher"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pid_file.exists() {
            assert!(
                Instant::now() < deadline,
                "the launcher's command did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let command: libc::pid_t = std::fs::read_to_string(&pid_file)
            .expect("the command's pid")
            .trim()
            .parse()
            .expect("a pid");
        let alive = || {
            // SAFETY: signal 0 only checks the process exists.
            unsafe { libc::kill(command, 0) == 0 }
        };
        assert!(alive(), "the command runs");

        launcher.0.kill().expect("SIGKILL the launcher");
        launcher.0.wait().expect("reap the launcher");
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let survived = alive();
        if survived {
            // SAFETY: clean up the command the test started.
            unsafe { libc::kill(command, libc::SIGKILL) };
        }
        assert!(!survived, "the command {command} outlived its launcher");
    }

    /// The watchdog is reaped whether the command ran or could not start:
    /// the stand-in leaves no child behind.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_the_stand_in_leaves_no_child_behind() {
        let no_child_left = || {
            let mut status = 0;
            // SAFETY: a non-blocking wait for any child of this process.
            let waited = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            waited == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
        };
        let status = run_as_stand_in(std::process::Command::new("sh").args(["-c", "exit 3"]))
            .expect("run the command");
        assert_eq!(stand_in_exit_code(status), 3);
        assert!(
            no_child_left(),
            "the watchdog of a command that ran is reaped"
        );

        let error = run_as_stand_in(&mut std::process::Command::new(
            "/nonexistent/ah-forward-signals-test-command",
        ))
        .expect_err("a command that does not exist");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
        assert!(
            no_child_left(),
            "the watchdog of a command that never ran is reaped"
        );
    }

    /// The test binary re-run as a stand-in launcher under the real command
    /// supervisor: the directory its command (the "agent") reports to (see
    /// `on_macos_a_supervisors_tree_stop_reaches_the_command_once`).
    #[cfg(target_os = "macos")]
    const TREE_STOP_ROLE_ENV: &str = "AH_FORWARD_SIGNALS_TEST_TREE_STOP_DIR";

    /// What is stopped (`SIGSTOP`, as job control would) when the recorder
    /// asks the supervisor to stop its tree.
    #[cfg(target_os = "macos")]
    #[derive(Clone, Copy, Debug)]
    enum Stopped {
        /// Nothing: the launcher and its command run.
        Nothing,
        /// The launcher alone; its command runs.
        Launcher,
        /// The launcher and its command.
        LauncherAndCommand,
    }

    /// `specs/CLI/server.md` § "Signals and exit status": each stop signal
    /// reaches the agent exactly once. Under the real command supervisor
    /// (`crate::command_supervisor::supervise_command`, in a forked,
    /// single-threaded child of this test, which stands in for the recorder
    /// and asks for the stop through a real `StopChannel`), a stand-in
    /// launcher (`run_as_stand_in`, this test binary re-run) waits for a
    /// command that logs every `SIGTERM` it receives. The supervisor's
    /// retirement sends `SIGTERM` (then `SIGCONT`) to every member, the
    /// launcher and the command alike, so the launcher must not pass its
    /// copy on. Darwin reports a signal's sender only when it is delivered at
    /// once, so the case that matters — the launcher's `SIGTERM` pending — is
    /// made deterministic by stopping the launcher (and its command) before
    /// the request; a stop addressed to the launcher alone, sent after the
    /// tree's, must still be passed on.
    ///
    /// Nothing is mocked: real processes, real signals, the production
    /// supervisor and forwarding. `sh` and `sleep` stand in for the agent,
    /// because only the signals it receives matter here.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::serial(process_state)]
    fn on_macos_a_supervisors_tree_stop_reaches_the_command_once() {
        if let Some(dir) = std::env::var_os(TREE_STOP_ROLE_ENV) {
            // The launcher, under the supervisor (which named its record of
            // tree-wide stops in AH_TREE_STOP_RECORD): its command logs each
            // SIGTERM, and
            // after the first runs on for a while, so a second copy passed
            // on by the launcher lands while it runs. It spins rather than
            // sleeps, so it takes each signal at once: a second copy sent
            // while the first is still pending would merge with it (a
            // standard signal is pending at most once) and go unseen.
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::write(dir.join("launcher.pid"), std::process::id().to_string());
            let mut command = std::process::Command::new("sh");
            command.args([
                "-c",
                "d=$1; t=0; i=0; trap 'echo TERM >> \"$d/terms\"; t=1' TERM; \
                 echo $$ > \"$d/agent.tmp\"; mv \"$d/agent.tmp\" \"$d/agent.pid\"; \
                 while :; do \
                 if [ $t = 1 ]; then i=$((i+1)); [ $i -ge 40000 ] && exit 0; fi; done",
                "sh",
            ]);
            command.arg(&dir);
            let code = run_as_stand_in(&mut command).map_or(70, stand_in_exit_code);
            std::process::exit(code);
        }

        // (what is stopped, whether a stop is then addressed to the launcher
        // alone, rounds). The stop to the launcher alone is sent once the
        // command has logged the tree's, so the launcher has taken the tree's
        // by then (two pending copies of a signal merge into one, which would
        // leave nothing to pass on): the command must log it too.
        let mut results = Vec::new();
        for (stopped, to_the_launcher_too, rounds) in [
            (Stopped::Nothing, false, 10),
            (Stopped::Nothing, true, 10),
            (Stopped::Launcher, false, 10),
            (Stopped::LauncherAndCommand, false, 10),
        ] {
            for round in 0..rounds {
                let terms = tree_stop_round(stopped, to_the_launcher_too);
                results.push((stopped, to_the_launcher_too, round, terms));
            }
        }
        let wrong: Vec<_> = results
            .iter()
            .filter(|(_, too, _, terms)| *terms != 1 + usize::from(*too))
            .collect();
        assert!(
            wrong.is_empty(),
            "the stops reached the command other than once each in {} of {} rounds \
             (what was stopped, a stop to the launcher too, round, SIGTERMs received): \
             {wrong:?}",
            wrong.len(),
            results.len()
        );
    }

    /// One round of `on_macos_a_supervisors_tree_stop_reaches_the_command_once`:
    /// how many `SIGTERM`s the command received. With `to_the_launcher_too`,
    /// a `SIGTERM` addressed to the launcher alone follows the tree's.
    #[cfg(target_os = "macos")]
    fn tree_stop_round(stopped: Stopped, to_the_launcher_too: bool) -> usize {
        use crate::command_supervisor::{StopChannel, supervise_command};

        let dir = tempfile::tempdir().expect("temp dir");
        let channel = StopChannel::new().expect("stop channel");
        let (key, fifo) = channel.env();
        let mut launcher =
            std::process::Command::new(std::env::current_exe().expect("this test binary"));
        launcher
            .args([
                "--exact",
                "forward_signals::tests::on_macos_a_supervisors_tree_stop_reaches_the_command_once",
                "--nocapture",
            ])
            .env(TREE_STOP_ROLE_ENV, dir.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // The supervisor must be single-threaded (it blocks its signals in
        // its one thread): a forked child of this test is. It leads a process
        // group of its own, so nothing its tree sends its group reaches the
        // test, and this test is its parent, as the recorder is.
        // SAFETY: fork(2); the child only sets up and runs the supervisor,
        // then `_exit`s without returning into the harness.
        let supervisor = unsafe { libc::fork() };
        assert_ne!(supervisor, -1, "fork: {}", std::io::Error::last_os_error());
        if supervisor == 0 {
            // SAFETY: as above.
            unsafe {
                libc::setpgid(0, 0);
                std::env::set_var(key, fifo);
                let code = supervise_command(launcher, |_| {}).map_or(71, |exit| exit.code);
                libc::_exit(code);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let pid_in = |name: &str| -> libc::pid_t {
            loop {
                if let Some(pid) = std::fs::read_to_string(dir.path().join(name))
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
                {
                    return pid;
                }
                assert!(Instant::now() < deadline, "{name} never written");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let (launcher, command) = (pid_in("launcher.pid"), pid_in("agent.pid"));
        let stop = |pid: libc::pid_t| {
            // SAFETY: stops a process of the tree this test started.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
            // `SSTOP` (4) in xnu's `bsd/sys/proc.h`, as `PROC_PIDTBSDINFO`
            // reports a process's state.
            let is_stopped = || {
                // SAFETY: plain data, filled by the kernel for our own
                // user's process.
                let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
                let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
                let read = unsafe {
                    libc::proc_pidinfo(
                        pid,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        (&mut info as *mut libc::proc_bsdinfo).cast(),
                        size,
                    )
                };
                read == size && info.pbi_status == 4
            };
            while !is_stopped() {
                assert!(Instant::now() < deadline, "{pid} did not stop");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        match stopped {
            Stopped::Nothing => {}
            Stopped::Launcher => stop(launcher),
            Stopped::LauncherAndCommand => {
                stop(launcher);
                stop(command);
            }
        }
        // The recorder's stop: the request, then the signal.
        channel.request(libc::SIGTERM).expect("request a stop");
        // SAFETY: signals the child this test forked.
        assert_eq!(unsafe { libc::kill(supervisor, libc::SIGTERM) }, 0);
        let terms = dir.path().join("terms");
        if to_the_launcher_too {
            while std::fs::read_to_string(&terms).unwrap_or_default().is_empty() {
                assert!(
                    Instant::now() < deadline,
                    "the command never logged a SIGTERM"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            // SAFETY: signals a process of the tree this test started.
            assert_eq!(unsafe { libc::kill(launcher, libc::SIGTERM) }, 0);
        }
        let mut status = 0;
        loop {
            // SAFETY: waits for the child this test forked.
            let reaped = unsafe { libc::waitpid(supervisor, &mut status, libc::WNOHANG) };
            if reaped == supervisor {
                break;
            }
            if Instant::now() >= deadline {
                // SAFETY: the tree this test started, and its supervisor.
                unsafe {
                    libc::kill(command, libc::SIGKILL);
                    libc::kill(launcher, libc::SIGKILL);
                    libc::kill(supervisor, libc::SIGKILL);
                    libc::waitpid(supervisor, &mut status, 0);
                }
                panic!("the supervisor did not exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the supervisor ended {status:#x} (the command exits 0 after a SIGTERM)"
        );
        std::fs::read_to_string(&terms).unwrap_or_default().lines().count()
    }
}
