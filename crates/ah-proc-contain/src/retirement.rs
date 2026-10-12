// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-local adoption and bounded teardown primitives.
//!
//! Use [`Subreaper::acquire`] in a dedicated single-threaded session launcher
//! before spawning. Arm a [`Guard`] at the launcher PID and start time, then
//! use [`Walker::remember_where`] to select descendants (for example by mount
//! namespace). Use a fresh guard per selection; do not mix remembered members
//! from unrelated predicates. [`Retirement::step`] sends TERM, optionally CONT for stopped
//! jobs, then KILL after the grace deadline. Call it on child exits or at
//! [`Retirement::next_deadline`], and reap children separately with waitpid.
//! [`RetirementState::TimedOut`] is an incomplete retirement, not proof of
//! absence. Unknown or hidden processes must not be reported as dead.
//!
//! [`crate::command_supervisor::DeferredSignals`] can defer termination while
//! the launcher tears down resources. These process-wide operations belong in
//! a dedicated launcher, never a multi-session daemon. Darwin cannot adopt
//! orphans: descendants double-forking between snapshots may escape.

use crate::walk::{Guard, Walker};
use std::{
    io,
    time::{Duration, Instant},
};

/// Restores the previous Linux subreaper setting on drop. On Darwin this is
/// a no-op: callers must retain the documented snapshot-containment limit.
pub struct Subreaper {
    #[cfg(target_os = "linux")]
    previous: libc::c_int,
}

impl Subreaper {
    /// Acquire session-local orphan adoption before any child is spawned.
    pub fn acquire() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        unsafe {
            let mut previous = 0;
            if libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut previous, 0, 0, 0) == -1
                || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { previous })
        }
        #[cfg(not(target_os = "linux"))]
        Ok(Self {})
    }
}

impl Drop for Subreaper {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        unsafe {
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, self.previous, 0, 0, 0);
        }
    }
}

/// A bounded TERM → optional CONT → KILL schedule. Deadlines never slide.
pub struct Retirement {
    force_at: Instant,
    abandon_at: Instant,
    next: Instant,
    started: bool,
    resume: bool,
}

/// Outcome of one teardown step. Callers own reaping and status propagation.
#[derive(Debug, PartialEq, Eq)]
pub enum RetirementState {
    /// Another child event or deadline is needed.
    Pending,
    /// All selected identities are proven exited, and the scan was complete.
    Complete,
    /// The budget expired; listed PIDs are remembered, unconfirmed survivors.
    /// An empty list can still mean an incomplete process-table observation.
    TimedOut(Vec<i32>),
}

impl Retirement {
    /// Begin a schedule, with an independently bounded post-KILL budget.
    pub fn new(grace: Duration, kill_budget: Duration, resume: bool) -> Self {
        let now = Instant::now();
        Self {
            force_at: now + grace,
            abandon_at: now + grace + kill_budget,
            next: now,
            started: false,
            resume,
        }
    }

    /// Next time the caller should step even without a child event.
    pub fn next_deadline(&self) -> Instant {
        self.next
    }

    /// Advance teardown, revalidating ancestry and the predicate at each signal.
    /// Keep the predicate stable across calls; a namespace change must not
    /// accidentally broaden the selected set. `include` must be quick and
    /// nonblocking so its runtime does not defeat the caller's time budget.
    pub fn step(
        &mut self,
        walker: &mut Walker,
        guard: &mut Guard,
        mut include: impl FnMut(i32) -> bool,
    ) -> RetirementState {
        let now = Instant::now();
        if now >= self.abandon_at {
            return RetirementState::TimedOut(guard.survivors());
        }
        walker.remember_where(guard, &mut include);
        if guard.armed() && guard.members_complete() && guard.members_have_exited() {
            return RetirementState::Complete;
        }
        if !self.started {
            guard.signal_members_where(libc::SIGTERM, &mut include);
            if self.resume {
                guard.signal_members_where(libc::SIGCONT, &mut include);
            }
            self.started = true;
        }
        if now >= self.force_at {
            walker.kill_tree_where(guard, &mut include);
            guard.signal_members_where(libc::SIGKILL, &mut include);
            self.next = (now + Duration::from_millis(100)).min(self.abandon_at);
        } else {
            self.next = self.force_at;
        }
        RetirementState::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_log::{ensure, logged},
        walk::start_time,
    };
    use std::{
        io::BufRead,
        process::{Child, Command, Stdio},
    };

    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Real stopped children prove that CONT delivers a pending TERM, and
    /// a filtered scan never broadens termination to an unrelated child.
    #[test]
    fn retirement_filtered_stopped_child_receives_term_then_cont() {
        logged(
            "retirement_filtered_stopped_child_receives_term_then_cont",
            |log| {
                let mut child = OwnedChild(Command::new("python3").args(["-c",
                "import signal,sys; signal.signal(signal.SIGTERM, lambda *_: sys.exit(17)); print('ready', flush=True); signal.pause()"
            ]).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?);
                let mut neighbor =
                    OwnedChild(Command::new("sleep").arg("30").spawn().map_err(|e| e.to_string())?);
                let stdout = child.0.stdout.take().ok_or("missing stdout")?;
                let mut ready = String::new();
                std::io::BufReader::new(stdout)
                    .read_line(&mut ready)
                    .map_err(|e| e.to_string())?;
                ensure!(log, ready == "ready\n", "child ready");
                let pid = child.0.id() as i32;
                unsafe {
                    libc::kill(pid, libc::SIGSTOP);
                    let mut status = 0;
                    ensure!(
                        log,
                        libc::waitpid(pid, &mut status, libc::WUNTRACED) == pid
                            && libc::WIFSTOPPED(status),
                        "child stopped"
                    );
                }
                let me = std::process::id() as i32;
                let mut guard =
                    Guard::new(me, start_time(me).ok_or("caller identity")?).ok_or("guard")?;
                let mut walker = Walker::with_capacity(64);
                let mut retirement =
                    Retirement::new(Duration::from_secs(2), Duration::from_secs(1), true);
                let state = retirement.step(&mut walker, &mut guard, |candidate| candidate == pid);
                ensure!(
                    log,
                    state == RetirementState::Pending,
                    "first step: {state:?}"
                );
                let deadline = Instant::now() + Duration::from_secs(1);
                let status = loop {
                    if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                        break status;
                    }
                    ensure!(
                        log,
                        Instant::now() < deadline,
                        "TERM/CONT must finish before KILL"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                };
                ensure!(log, status.code() == Some(17), "TERM handler ran: {status}");
                ensure!(
                    log,
                    neighbor.0.try_wait().map_err(|e| e.to_string())?.is_none(),
                    "excluded neighbor alive"
                );
                let state = retirement.step(&mut walker, &mut guard, |candidate| candidate == pid);
                ensure!(
                    log,
                    state == RetirementState::Complete,
                    "retired: {state:?}"
                );
                Ok(())
            },
        );
    }
    #[test]
    fn retirement_filtered_force_kills_only_selected_descendants() {
        use std::os::unix::process::ExitStatusExt;
        logged(
            "retirement_filtered_force_kills_only_selected_descendants",
            |log| {
                let mut child = OwnedChild(Command::new("python3").args(["-c",
                "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); signal.pause()"
            ]).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?);
                let mut neighbor =
                    OwnedChild(Command::new("sleep").arg("30").spawn().map_err(|e| e.to_string())?);
                let stdout = child.0.stdout.take().ok_or("missing stdout")?;
                let mut ready = String::new();
                std::io::BufReader::new(stdout)
                    .read_line(&mut ready)
                    .map_err(|e| e.to_string())?;
                ensure!(log, ready == "ready\n", "child ready");
                let pid = child.0.id() as i32;
                let me = std::process::id() as i32;
                let mut guard =
                    Guard::new(me, start_time(me).ok_or("caller identity")?).ok_or("guard")?;
                let mut walker = Walker::with_capacity(64);
                let mut retirement = Retirement::new(Duration::ZERO, Duration::from_secs(1), true);
                retirement.step(&mut walker, &mut guard, |candidate| candidate == pid);
                let deadline = Instant::now() + Duration::from_secs(1);
                let status = loop {
                    if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                        break status;
                    }
                    ensure!(log, Instant::now() < deadline, "KILL must finish");
                    std::thread::sleep(Duration::from_millis(10));
                };
                ensure!(
                    log,
                    status.signal() == Some(libc::SIGKILL),
                    "KILL delivered: {status}"
                );
                ensure!(
                    log,
                    neighbor.0.try_wait().map_err(|e| e.to_string())?.is_none(),
                    "excluded neighbor alive"
                );
                Ok(())
            },
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn session_adoption_and_signal_deferral_restore_prior_state() {
        logged(
            "session_adoption_and_signal_deferral_restore_prior_state",
            |log| {
                const ROLE: &str = "AH_CONTAIN_SCOPED_STATE_TEST";
                if std::env::var_os(ROLE).is_none() {
                    let (status, output) = crate::test_log::rerun(
                        module_path!(),
                        "session_adoption_and_signal_deferral_restore_prior_state",
                        &[(ROLE, std::ffi::OsStr::new("child"))],
                        Duration::from_secs(10),
                    )?;
                    log.line(output);
                    ensure!(
                        log,
                        status.is_some_and(|status| status.success()),
                        "scoped process state restored: {status:?}"
                    );
                    return Ok(());
                }
                unsafe {
                    let mut original = 0;
                    ensure!(
                        log,
                        libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut original, 0, 0, 0) == 0,
                        "read original adoption"
                    );
                    let adoption = Subreaper::acquire().map_err(|e| e.to_string())?;
                    let mut active = 0;
                    libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut active, 0, 0, 0);
                    ensure!(log, active == 1, "subreaper acquired");
                    drop(adoption);
                    libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut active, 0, 0, 0);
                    ensure!(log, active == original, "subreaper restored");
                    let mut before: libc::sigset_t = std::mem::zeroed();
                    libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut before);
                    let signals = crate::command_supervisor::DeferredSignals::new()
                        .map_err(|e| e.to_string())?;
                    libc::raise(libc::SIGTERM);
                    let mut pending: libc::sigset_t = std::mem::zeroed();
                    libc::sigpending(&mut pending);
                    ensure!(
                        log,
                        libc::sigismember(&pending, libc::SIGTERM) == 1,
                        "TERM deferred"
                    );
                    let timeout = libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    };
                    ensure!(
                        log,
                        libc::sigtimedwait(&pending, std::ptr::null_mut(), &timeout)
                            == libc::SIGTERM,
                        "consume test request before restoring default action"
                    );
                    drop(signals);
                    let mut after: libc::sigset_t = std::mem::zeroed();
                    libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut after);
                    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1, libc::SIGCHLD] {
                        ensure!(
                            log,
                            libc::sigismember(&before, signal) == libc::sigismember(&after, signal),
                            "restored mask for {signal}"
                        );
                    }
                }
                Ok(())
            },
        );
    }
}
