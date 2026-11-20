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

use crate::deferral::DeferredSignals;
use crate::retirement::{Retirement, RetirementState, Subreaper};
use crate::walk::{Guard, Walker, start_time};
use std::{ffi::OsString, io, os::unix::process::CommandExt, process::Command, time::Duration};

/// Private re-exec mode, handled before the application's runtime starts.
pub const ARGUMENT: &str = "__ah-supervise-command-tree";

/// How long the members of a retired tree get to act on the graceful signal
/// before `SIGKILL` (`specs/CLI/server.md` § "Signals and exit status").
///
/// It must cover what a tree is specified to do after a stop: the agent's own
/// clean-up, then the forwarding launch's settlement of its session row,
/// which records the session's Git end (several `git` processes) before the
/// row is written, and its exit with the agent's status. With 2 s, a
/// recorder-wrapped `ah agent start` on a loaded macOS host (load 50 on 16
/// cores) was still running those `git` processes when the `SIGKILL` came:
/// the Git end was lost and the recorder reported 137 instead of the agent's
/// own code. A tree that ends sooner is not held back by it.
pub const GRACE: Duration = Duration::from_secs(5);
/// How long the kernel then gets to finish the members after `SIGKILL`.
const KILL_BUDGET: Duration = Duration::from_secs(2);

/// The dispositions the supervisor changes for itself — `SIGINT` and
/// `SIGQUIT` ignored, `SIGCHLD` not ignored — as it inherited them, to give
/// the command back exactly what it would have inherited: a background job's
/// ignored `SIGINT` stays ignored in it.
struct Inherited([(libc::c_int, libc::sigaction); 3]);

impl Inherited {
    fn save() -> io::Result<Self> {
        let mut saved = [(libc::SIGINT, unsafe {
            std::mem::zeroed::<libc::sigaction>()
        }); 3];
        for ((signal, action), wanted) in
            saved.iter_mut().zip([libc::SIGINT, libc::SIGQUIT, libc::SIGCHLD])
        {
            *signal = wanted;
            // SAFETY: a null new action only queries.
            if unsafe { libc::sigaction(wanted, std::ptr::null(), action) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self(saved))
    }

    fn ignored(&self, wanted: libc::c_int) -> bool {
        self.0
            .iter()
            .any(|(signal, action)| *signal == wanted && action.sa_sigaction == libc::SIG_IGN)
    }

    /// An async-signal-safe hook for `CommandExt::pre_exec`.
    fn child_restore_hook(&self) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static + use<> {
        let saved = self.0;
        move || {
            for (signal, action) in &saved {
                // SAFETY: restoring what sigaction returned; async-signal-safe.
                if unsafe { libc::sigaction(*signal, action, std::ptr::null_mut()) } == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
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
    run_if_requested_observed(|_| {})
}

/// Trusted lifecycle observations, delivered before descendant retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandEvent {
    /// The command successfully crossed exec (Command::spawn's error pipe).
    Started,
    /// The command exited; remaining descendants have not been signalled yet.
    BeforeTeardown,
    /// The command could not be executed.
    NotStarted,
}

/// As [`run_if_requested`], with an observer in the owning supervisor. The
/// observer must finish promptly and must not spawn runtime threads.
pub fn run_if_requested_observed(observer: impl FnMut(CommandEvent)) -> io::Result<Option<Exit>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return Ok(None);
    }
    let args: Vec<_> = args.collect();
    let (program, arguments) = args
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing supervised command"))?;
    let mut command = Command::new(program);
    command.args(arguments);
    supervise_command(command, observer).map(Some)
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

/// Run one configured command from a fresh, single-threaded supervisor.
/// Used by the sandbox setup helper too, so both teardown boundaries deliver
/// the same lifecycle observation. Never call from a multithreaded runtime.
pub fn supervise_command(
    mut command: Command,
    mut observer: impl FnMut(CommandEvent),
) -> io::Result<Exit> {
    let program = command.get_program().to_os_string();
    let parent = unsafe { libc::getppid() };
    let inherited = Inherited::save()?;
    // An inherited SIG_IGN would auto-reap the root and lose its status; it
    // is reset before deferral, so SIGCHLD is deferred (and so wakes us).
    if inherited.ignored(libc::SIGCHLD)
        && unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error());
    }
    // This is a private process which exits immediately after returning. Keep
    // signals blocked through return so late requests cannot replace its code.
    // A signal the supervisor inherited ignored (`nohup`: SIGHUP) stays
    // ignored, and so never requests a retirement.
    let signals = std::mem::ManuallyDrop::new(DeferredSignals::new()?);
    let _adoption = Subreaper::acquire()?;
    let pid = unsafe { libc::getpid() };
    let started = start_time(pid).ok_or_else(|| io::Error::other("cannot identify supervisor"))?;
    let mut guard = Guard::unarmed();
    if !guard.arm(pid, started) {
        return Err(io::Error::other("cannot validate supervisor containment"));
    }
    let mut walker = Walker::with_capacity(64);
    // The agent keeps the original foreground group and terminal job
    // control. Ctrl-C/QUIT go to it, never authorize tree teardown here.
    for signal in [libc::SIGINT, libc::SIGQUIT] {
        if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    // Darwin has no queued signals, so the retirement's signals cannot be
    // marked tree-wide (`walk::TREE_SIGNAL`): name this supervisor to the
    // command instead, so a forwarding launcher in the tree (`ah agent
    // start` waiting for its agent) does not pass on a stop its child was
    // sent too. Every signal this supervisor sends its tree is such a stop.
    #[cfg(target_os = "macos")]
    command.env(crate::walk::TREE_SIGNAL_SENDER_ENV, pid.to_string());
    unsafe {
        let mut restore_dispositions = inherited.child_restore_hook();
        let mut restore_mask = signals.child_restore_hook();
        command.pre_exec(move || {
            restore_dispositions()?;
            restore_mask()
        });
    }
    let root = match command.spawn() {
        Ok(child) => child.id() as libc::pid_t,
        Err(error) => {
            observer(CommandEvent::NotStarted);
            return Ok(not_started(&program, &error));
        }
    };
    observer(CommandEvent::Started);
    let mut root_status = None;
    let mut retirement: Option<Retirement> = None;
    let mut signal = 0;
    loop {
        let empty = loop {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped > 0 {
                if reaped == root {
                    root_status = Some(status);
                    // The recorder sees our exit only after retirement. Preserve
                    // the evidence here, while adopted jobs are still alive.
                    observer(CommandEvent::BeforeTeardown);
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
        // Linux: a subreaper with no child left has no descendant left.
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
        if retirement.is_none() && (signal != 0 || root_status.is_some()) {
            let graceful = if signal == libc::SIGHUP {
                libc::SIGHUP
            } else {
                libc::SIGTERM
            };
            retirement = Some(Retirement::new(GRACE, KILL_BUDGET, true).with_signal(graceful));
        }
        if let Some(retirement) = &mut retirement {
            if signal == libc::SIGUSR1 {
                retirement.hurry();
            }
            if let RetirementState::TimedOut(survivors) =
                retirement.step(&mut walker, &mut guard, |_| true)
            {
                // A stuck root has no status to propagate. Report failure
                // without claiming that termination completed.
                return Ok(Exit {
                    code: root_status.map(exit_code).unwrap_or(1),
                    retirement: RetirementState::TimedOut(survivors),
                });
            }
            // Children /proc does not show (hidepid) are still ours to kill.
            #[cfg(target_os = "linux")]
            if retirement.forcing() {
                walker.kill_children(&guard, libc::SIGKILL);
            }
        }
        let mut timeout = if cfg!(target_os = "macos") {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(86400)
        };
        if let Some(retirement) = &retirement {
            timeout = timeout.min(
                retirement.next_deadline().saturating_duration_since(std::time::Instant::now()),
            );
        }
        signal = signals.wait_from(timeout, parent)?;
        // Darwin has no subreaper: remember members while they are still
        // below us, before their parents exit and orphan them to launchd.
        #[cfg(target_os = "macos")]
        if retirement.is_none() {
            walker.remember(&mut guard);
        }
    }
}
