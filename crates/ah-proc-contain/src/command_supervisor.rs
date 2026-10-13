// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A dedicated supervisor for a command whose stdio is inherited (including a
//! controlling PTY). Unlike a process group, Linux subreaper adoption retains
//! double-forked descendants after `setsid()`. This process owns only this
//! command: never turn a multi-session daemon into its subreaper.
//!
//! macOS uses the same identity-validated descendant walker, remembering
//! members before signalling their parents. It has no subreaper: a process
//! that double-forks between observations can escape discovery. This is the
//! documented snapshot-containment limitation, not evidence of full isolation.

use crate::retirement::{RetirementState, Subreaper};
use crate::walk::{Guard, Walker, start_time};
use std::{
    ffi::OsString,
    io,
    os::unix::process::CommandExt,
    process::Command,
    time::{Duration, Instant},
};

/// Private re-exec mode, handled before the application's runtime starts.
pub const ARGUMENT: &str = "__ah-supervise-command-tree";

/// Block lifecycle signals in the calling thread until explicitly consumed or
/// the guard is dropped. Acquire before spawning threads or children. Restore
/// the inherited mask in a child's pre_exec hook with [`Self::child_restore_hook`].
/// On drop pending signals are delivered according to the original mask.
pub struct DeferredSignals {
    #[cfg(target_os = "linux")]
    set: libc::sigset_t,
    previous: libc::sigset_t,
    thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl DeferredSignals {
    /// Defer TERM, HUP, USR1 and CHLD for a dedicated session launcher.
    pub fn new() -> io::Result<Self> {
        unsafe {
            let mut set = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1, libc::SIGCHLD] {
                libc::sigaddset(&mut set, signal);
            }
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous);
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
            Ok(Self {
                #[cfg(target_os = "linux")]
                set,
                previous,
                thread_bound: std::marker::PhantomData,
            })
        }
    }

    /// Restore the mask saved before deferral on this thread.
    pub fn restore(&self) -> io::Result<()> {
        self.child_restore_hook()()
    }

    /// An owned, async-signal-safe hook for `CommandExt::pre_exec`. Unlike the
    /// thread-bound guard, the copied mask can be moved into a spawn closure.
    pub fn child_restore_hook(
        &self,
    ) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static + use<> {
        let previous = self.previous;
        move || {
            let error = unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut())
            };
            if error == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(error))
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn wait(&self, timeout: Duration, parent: i32) -> io::Result<i32> {
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let signal = unsafe { libc::sigtimedwait(&self.set, &mut info, &timeout) };
        if signal == -1 {
            let error = io::Error::last_os_error();
            return if matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EINTR)) {
                Ok(0)
            } else {
                Err(error)
            };
        }
        // `si_pid` is only the kernel's word for kill(2) (SI_USER); a queued
        // signal (rt_sigqueueinfo, SI_QUEUE) carries whatever its sender
        // claims. A terminal hangup is the kernel's own (SI_KERNEL).
        let sender = unsafe { info.si_pid() };
        Ok(
            if signal != libc::SIGCHLD
                && ((info.si_code == libc::SI_USER && sender == parent)
                    || (signal == libc::SIGHUP && info.si_code == libc::SI_KERNEL))
            {
                signal
            } else {
                0
            },
        )
    }

    #[cfg(target_os = "macos")]
    fn wait(&self, timeout: Duration, _parent: i32) -> io::Result<i32> {
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // Darwin has no sigtimedwait. pselect atomically restores the mask
        // while asleep; SA_SIGINFO authenticates the delivered signal.
        let result = unsafe {
            libc::pselect(
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &timeout,
                &self.previous,
            )
        };
        if result == -1 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(io::Error::last_os_error());
        }
        Ok(MAC_SIGNAL.swap(0, std::sync::atomic::Ordering::Relaxed))
    }
}

impl Drop for DeferredSignals {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// `SI_USER` in Darwin's `<sys/signal.h>` (not in `libc` for Apple targets).
#[cfg(target_os = "macos")]
const MAC_SI_USER: i32 = 0x10001;
#[cfg(target_os = "macos")]
static MAC_PARENT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
#[cfg(target_os = "macos")]
static MAC_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
#[cfg(target_os = "macos")]
extern "C" fn mac_signal(signal: i32, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    use std::sync::atomic::Ordering;
    let info = unsafe { &*info };
    // Darwin has no sigqueue: every si_pid is the kernel's. Still accept only
    // what kill(2) reports (si_code 0 or SI_USER), never a queued code.
    if signal != libc::SIGCHLD
        && ((matches!(info.si_code, 0 | MAC_SI_USER)
            && info.si_pid == MAC_PARENT.load(Ordering::Relaxed))
            || (signal == libc::SIGHUP && info.si_pid == 0))
    {
        if signal == libc::SIGUSR1 {
            MAC_SIGNAL.store(signal, Ordering::Relaxed);
        } else {
            let _ = MAC_SIGNAL.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// How a supervised command ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Exit {
    /// Process exit code for the supervisor. A signal-killed command reports
    /// `128 + signal` (TERM = 143, KILL = 137); normal exits retain their code.
    /// This deliberately replaces portable-pty's generic signal exit code of 1.
    /// A root that never exited within the retirement budget reports 1; a
    /// command that could not be started reports 127 (not found) or 126.
    pub code: i32,
    /// [`RetirementState::TimedOut`] lists remembered descendants not proven
    /// exited when the post-KILL budget expired. It is never [`RetirementState::Pending`].
    pub retirement: RetirementState,
}

/// Run before starting runtime threads. The supervisor has no logger and its
/// stderr is the agent's terminal: the caller reports [`Exit::retirement`]
/// (lifecycle signals stay blocked, so it may start logging threads) and exits
/// with [`Exit::code`].
pub fn run_if_requested() -> io::Result<Option<Exit>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return Ok(None);
    }
    supervise(args.collect()).map(Some)
}

/// Executable for private re-exec. Linux's magic link keeps naming this image
/// even after a package upgrade unlinks it (current_exe then ends in deleted).
pub fn executable() -> io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok("/proc/self/exe".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::current_exe()
    }
}

fn exit_code(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

/// A command that could not be started: named on the agent's terminal, with
/// a shell's status — 127 when it does not exist, 126 when it exists but
/// cannot be executed (POSIX "Command Search and Execution").
fn not_started(program: &OsString, error: &io::Error) -> Exit {
    use std::io::Write;
    let _ = writeln!(
        io::stderr(),
        "ah: cannot run {}: {error}",
        program.to_string_lossy()
    );
    Exit {
        code: if error.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        },
        retirement: RetirementState::Complete,
    }
}

fn supervise(args: Vec<OsString>) -> io::Result<Exit> {
    let (program, arguments) = args
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing supervised command"))?;
    let parent = unsafe { libc::getppid() };
    // This is a private process which exits immediately after returning. Keep
    // signals blocked through return so late requests cannot replace its code.
    let signals = std::mem::ManuallyDrop::new(DeferredSignals::new()?);
    let _adoption = Subreaper::acquire()?;
    let pid = unsafe { libc::getpid() };
    let started = start_time(pid).ok_or_else(|| io::Error::other("cannot identify supervisor"))?;
    let mut guard = Guard::unarmed();
    if !guard.arm(pid, started) {
        return Err(io::Error::other("cannot validate supervisor containment"));
    }
    let mut walker = Walker::with_capacity(64);
    unsafe {
        #[cfg(target_os = "macos")]
        {
            MAC_PARENT.store(parent, std::sync::atomic::Ordering::Relaxed);
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = mac_signal as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1, libc::SIGCHLD] {
                if libc::sigaction(signal, &action, std::ptr::null_mut()) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        // An inherited SIG_IGN would auto-reap the root and lose its status.
        #[cfg(target_os = "linux")]
        if libc::signal(libc::SIGCHLD, libc::SIG_DFL) == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        // The agent keeps the original foreground group and terminal job
        // control. Ctrl-C/QUIT go to it, never authorize tree teardown here.
        for signal in [libc::SIGINT, libc::SIGQUIT] {
            if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let mut command = Command::new(program);
    command.args(arguments);
    unsafe {
        let mut restore_mask = signals.child_restore_hook();
        command.pre_exec(move || {
            for signal in [libc::SIGINT, libc::SIGQUIT] {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            restore_mask()
        });
    }
    let root = match command.spawn() {
        Ok(child) => child.id() as libc::pid_t,
        Err(error) => return Ok(not_started(program, &error)),
    };
    let mut root_status = None;
    let mut force_at = None;
    let mut abandon_at = None;
    let mut next_kill = Instant::now();
    let mut signal = 0;
    loop {
        let empty = loop {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped > 0 {
                if reaped == root {
                    root_status = Some(status);
                }
                continue;
            }
            let error = io::Error::last_os_error();
            if reaped == -1 && error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if reaped == -1 && error.raw_os_error() != Some(libc::ECHILD) {
                return Err(error);
            }
            break reaped == -1;
        };
        let now = Instant::now();
        if force_at.is_none() && (signal != 0 || root_status.is_some()) {
            walker.remember(&mut guard);
            if signal != libc::SIGUSR1 {
                guard.signal_members(if signal == libc::SIGHUP {
                    libc::SIGHUP
                } else {
                    libc::SIGTERM
                });
                guard.signal_members(libc::SIGCONT);
            }
            force_at = Some(now + Duration::from_secs(2));
        }
        if signal == libc::SIGUSR1 {
            force_at = Some(now);
        }
        if force_at.is_some_and(|at| now >= at) && now >= next_kill {
            abandon_at.get_or_insert(now + Duration::from_secs(2));
            walker.kill_tree(&mut guard);
            guard.signal_members(libc::SIGKILL);
            #[cfg(target_os = "linux")]
            walker.kill_children(&guard, libc::SIGKILL);
            next_kill = now + Duration::from_millis(100);
        }
        #[cfg(target_os = "linux")]
        let retired = empty;
        #[cfg(not(target_os = "linux"))]
        let retired = empty && walker.verify_dead(&guard);
        if retired {
            return root_status
                .map(|status| Exit {
                    code: exit_code(status),
                    retirement: RetirementState::Complete,
                })
                .ok_or_else(|| io::Error::other("lost command exit status"));
        }
        if abandon_at.is_some_and(|at| now >= at) {
            // A stuck root has no status to propagate. Report failure without
            // claiming that termination completed.
            return Ok(Exit {
                code: root_status.map(exit_code).unwrap_or(1),
                retirement: RetirementState::TimedOut(guard.survivors()),
            });
        }
        let mut timeout = if cfg!(target_os = "macos") {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(86400)
        };
        if let Some(at) = force_at {
            timeout = timeout.min(
                if now >= at { next_kill } else { at }.saturating_duration_since(Instant::now()),
            );
        }
        if let Some(at) = abandon_at {
            timeout = timeout.min(at.saturating_duration_since(Instant::now()));
        }
        signal = signals.wait(timeout, parent)?;
        #[cfg(target_os = "macos")]
        if force_at.is_none() {
            walker.remember(&mut guard);
        }
    }
}
