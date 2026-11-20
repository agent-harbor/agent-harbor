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

/// Whether `signal`/`info` is the kernel's terminal hangup.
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
    pub fn install() -> std::io::Result<Self> {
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
/// if this process dies (`PR_SET_PDEATHSIG(SIGKILL)`), so a launcher stopped
/// or killed by PID never leaves its command running on its own. The command
/// keeps this process's session, process group and terminal.
///
/// Blocking. The parent-death signal belongs to the forking **thread**
/// (`prctl(2)`), so call this on a thread that lives until it returns (for
/// Tokio, `spawn_blocking`), never hand the child to another thread.
/// See <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
pub fn run_as_stand_in(
    command: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    use std::os::unix::process::CommandExt;

    let forwarding = Forwarding::install()?;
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
    let mut child = command.spawn()?;
    forwarding.target(child.id() as libc::pid_t);
    let status = child.wait();
    drop(forwarding);
    status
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

    use super::*;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    /// A `siginfo_t` as `rt_sigqueueinfo` takes it: header, `si_pid`,
    /// `si_uid`, `si_value` (64-bit layout).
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

    fn received(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path).unwrap_or_default().lines().count()
    }

    /// Waits until the counting shell has recorded `count` forwards.
    ///
    /// The bound is on "did the trap run at all", not on how fast it ran: a
    /// forward is a `kill(2)` from a signal handler, then `sh` waking from
    /// `sleep 0.02`, taking the signal and appending a line. 300 ms of flat
    /// settling was enough on a quiet host and read 0 forwards instead of 1
    /// on the x86_64-linux shard of 0e65b8fd1b, a runner that finished the
    /// same 22142 tests in 1373 s where a quiet one takes 678 s. The exact
    /// count is still asserted by the caller, from the file, after this
    /// returns.
    fn settle_until(path: &std::path::Path, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while received(path) < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Flat settling, for an assertion that nothing was forwarded.
    ///
    /// A poll cannot serve those: it cannot tell "not forwarded" from "not
    /// yet". So this has to outlast the slowest run of the trap above on a
    /// host running the rest of the suite beside it -- the same latency
    /// `settle_until` waits out, for which 300 ms was measured to be too
    /// short.
    fn settle() {
        std::thread::sleep(Duration::from_secs(3));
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
        settle_until(&same, 1);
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
        settle_until(&same, 2);
        assert_eq!(received(&same), 2, "an unmarked queued signal is forwarded");

        // A command outside this group did not receive the terminal's.
        forwarding.target(elsewhere.0.id() as libc::pid_t);
        queue_to_self(libc::SIGTERM, libc::SI_KERNEL, 0);
        settle_until(&other, 1);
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
        settle_until(&count, 1);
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
        settle_until(&log, 2);
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            seen.lines().collect::<Vec<_>>(),
            vec!["HUP", "CONT"],
            "the hangup and its SIGCONT are passed on once each: {seen:?}"
        );
        drop(forwarding);
        SESSION_LEADER.store(false, Ordering::SeqCst);
    }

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
}
