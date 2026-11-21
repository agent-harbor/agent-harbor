// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-local adoption and bounded teardown primitives.
//!
//! Use [`Subreaper::acquire`] in a dedicated session launcher before
//! spawning. Arm a [`Guard`] at the launcher PID and start time, then let a
//! [`Retirement`] select descendants with a predicate on each [`Entry`] (for
//! example by mount namespace). Use a fresh guard per selection; do not mix
//! remembered members from unrelated predicates. [`Retirement::step`] sends
//! TERM (or the signal given to [`Retirement::with_signal`]), optionally CONT
//! for stopped jobs, to every selected member once — and to a member that
//! appears during the grace period once it is orphaned — then KILL after the
//! grace deadline, or at once after [`Retirement::hurry`]. Call it on child events or at
//! [`Retirement::next_deadline`], and reap children separately with waitpid.
//! [`RetirementState::TimedOut`] is an incomplete retirement, not proof of
//! absence. Unknown or hidden processes must not be reported as dead.
//!
//! [`crate::deferral`] holds termination signals back while the launcher
//! tears down resources. These process-wide operations belong in a dedicated
//! launcher, never a multi-session daemon. Darwin cannot adopt orphans:
//! descendants double-forking between snapshots may escape.

use crate::walk::{Entry, Guard, Walker};
use std::{
    io,
    time::{Duration, Instant},
};

/// How often a forced retirement kills again what is still there.
const KILL_INTERVAL: Duration = Duration::from_millis(100);

/// Makes processes orphaned below this one re-parent to it instead of `init`
/// (Linux `PR_SET_CHILD_SUBREAPER`), through `setsid`, double forks and
/// nested namespaces, so they stay descendants a [`Retirement`] can find; see
/// <https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html>.
/// It must be acquired before the session starts: a process is re-parented
/// when its parent dies, and one re-parented to `init` can no longer be told
/// apart from anybody else's. The previous setting returns on drop. On
/// Darwin this is a no-op: callers must retain the documented
/// snapshot-containment limit.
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

/// A bounded TERM → optional CONT → KILL schedule. Deadlines never slide
/// later; [`Retirement::hurry`] only brings them forward.
pub struct Retirement {
    force_at: Instant,
    abandon_at: Instant,
    kill_budget: Duration,
    next: Instant,
    signal: libc::c_int,
    resume: bool,
    hurried: bool,
    /// Whether the first step (which asks every member) has run.
    started: bool,
    /// Per member (by index): whether it was sent the graceful signal.
    asked: Vec<bool>,
    terminated: Vec<i32>,
    killed: Vec<i32>,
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
    /// Begin a schedule — `SIGTERM`, `grace`, then `SIGKILL` — with an
    /// independently bounded post-KILL budget. With `resume`, `SIGCONT`
    /// follows the graceful signal, so a stopped process (a background job
    /// that read the terminal, a Ctrl-Z'd one) can act on it, as systemd's
    /// stop does.
    pub fn new(grace: Duration, kill_budget: Duration, resume: bool) -> Self {
        let now = Instant::now();
        Self {
            force_at: now + grace,
            abandon_at: now + grace + kill_budget,
            kill_budget,
            next: now,
            signal: libc::SIGTERM,
            resume,
            hurried: false,
            started: false,
            asked: Vec::new(),
            terminated: Vec::new(),
            killed: Vec::new(),
        }
    }

    /// Ask with `signal` instead of `SIGTERM` (a terminal hangup passes its
    /// `SIGHUP` on).
    pub fn with_signal(mut self, signal: libc::c_int) -> Self {
        self.signal = signal;
        self
    }

    /// End the grace period now: the next step kills, and the post-KILL
    /// budget starts now (if that is sooner). Members not yet asked are not
    /// asked any more.
    pub fn hurry(&mut self) {
        self.hurried = true;
        let now = Instant::now();
        if now < self.force_at {
            self.force_at = now;
            self.abandon_at = self.abandon_at.min(now + self.kill_budget);
        }
        self.next = now;
    }

    /// Whether [`Self::hurry`] was called.
    pub fn hurried(&self) -> bool {
        self.hurried
    }

    /// Whether the grace period is over (steps kill now).
    pub fn forcing(&self) -> bool {
        Instant::now() >= self.force_at
    }

    /// Next time the caller should step even without a child event.
    pub fn next_deadline(&self) -> Instant {
        self.next
    }

    /// The PIDs sent the graceful signal so far.
    pub fn terminated(&self) -> &[i32] {
        &self.terminated
    }

    /// The PIDs sent `SIGKILL` so far (each once).
    pub fn killed(&self) -> &[i32] {
        &self.killed
    }

    /// Send the graceful signal (then `SIGCONT`) to the members not asked yet:
    /// on the first step every member; later, a member only once its parent
    /// is the anchor. A process started during the grace by a member that is
    /// still alive — a clean-up command its `SIGTERM` trap runs — is that
    /// member's business until the grace ends; one that has lost its parent
    /// (adopted by the anchor, a subreaper) has nobody else to ask it.
    fn ask(&mut self, guard: &mut Guard, include: &mut impl FnMut(&Entry) -> bool) {
        self.asked.resize(guard.member_count(), false);
        let (first, anchor) = (!self.started, guard.anchor());
        let (asked, terminated) = (&mut self.asked, &mut self.terminated);
        let mut newly = Vec::new();
        guard.signal_members_marked(
            self.signal,
            true,
            |index, entry| {
                !asked.get(index).copied().unwrap_or(true)
                    && (first || entry.ppid() == anchor)
                    && include(entry)
            },
            |index, pid| {
                newly.push(index);
                terminated.push(pid);
            },
        );
        for index in &newly {
            if let Some(slot) = asked.get_mut(*index) {
                *slot = true;
            }
        }
        if self.resume && !newly.is_empty() {
            guard.signal_members_matching(
                libc::SIGCONT,
                |index, entry| newly.contains(&index) && include(entry),
                |_, _| {},
            );
        }
    }

    /// Advance teardown, revalidating ancestry and the predicate at each signal.
    /// Keep the predicate stable across calls; a namespace change must not
    /// accidentally broaden the selected set. `include` must be quick and
    /// nonblocking so its runtime does not defeat the caller's time budget.
    pub fn step(
        &mut self,
        walker: &mut Walker,
        guard: &mut Guard,
        mut include: impl FnMut(&Entry) -> bool,
    ) -> RetirementState {
        let now = Instant::now();
        if now >= self.abandon_at {
            return RetirementState::TimedOut(guard.survivors());
        }
        walker.remember_where(guard, &mut include);
        let forcing = now >= self.force_at;
        self.next = if forcing {
            (now + KILL_INTERVAL).min(self.abandon_at)
        } else {
            self.force_at
        };
        if guard.armed() && guard.members_complete() && guard.members_have_exited() {
            return RetirementState::Complete;
        }
        if !forcing {
            self.ask(guard, &mut include);
        }
        self.started = true;
        if forcing {
            let killed = &mut self.killed;
            let mut note = |pid| {
                if !killed.contains(&pid) {
                    killed.push(pid);
                }
            };
            walker.kill_tree_where(guard, &mut include, &mut note);
            guard.signal_members_matching(
                libc::SIGKILL,
                |_, entry| include(entry),
                |_, pid| note(pid),
            );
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

    /// A child that retirement must leave alone, and that the assertions
    /// read as still running when the test ends.
    ///
    /// Its own lifetime bounds nothing: `OwnedChild` kills and reaps it on
    /// drop, and what is asserted is that a filtered scan did not touch it.
    /// So the sleep only has to outlast every wait in the test. 30 seconds of
    /// it did not on the aarch64-darwin shard of 18a942fc43, where both
    /// filtered tests reached their retirement assertions, passed every one
    /// of them, and then failed on `excluded neighbor alive` at 44.330 s and
    /// 45.189 s -- the bystander had exited on its own while the suite around
    /// it ran beside a 4.5 h nix build on the same host (run 44844931917, job
    /// 136662967465). Ten minutes is not a latency claim either; it is longer
    /// than this test can take and still be a test.
    fn bystander() -> Result<OwnedChild, String> {
        Ok(OwnedChild(
            Command::new("sleep").arg("600").spawn().map_err(|e| e.to_string())?,
        ))
    }

    /// Real stopped children prove that CONT delivers a pending TERM, and
    /// a filtered scan never broadens termination to an unrelated child.
    #[test]
    #[serial_test::parallel(process_state)]
    fn retirement_filtered_stopped_child_receives_term_then_cont() {
        logged(
            "retirement_filtered_stopped_child_receives_term_then_cont",
            |log| {
                let mut child = OwnedChild(Command::new("python3").args(["-c",
                "import signal,sys; signal.signal(signal.SIGTERM, lambda *_: sys.exit(17)); print('ready', flush=True); signal.pause()"
            ]).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?);
                let mut neighbor = bystander()?;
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
                let state =
                    retirement.step(&mut walker, &mut guard, |candidate| candidate.pid() == pid);
                ensure!(
                    log,
                    state == RetirementState::Pending,
                    "first step: {state:?}"
                );
                // Only a later `step` kills, and this loop makes none: what
                // proves the TERM handler ran rather than a KILL is the exit
                // code asserted below, not this clock. So the wait is a
                // liveness bound -- `python3` resuming from SIGSTOP, running
                // its handler and exiting. One second of it was missed by
                // 10 ms on the x86_64-linux shard of 0e65b8fd1b, a runner
                // that finished the same 22142 tests in 1373 s where a quiet
                // one takes 678 s.
                let deadline = Instant::now() + Duration::from_secs(30);
                let status = loop {
                    if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                        break status;
                    }
                    ensure!(
                        log,
                        Instant::now() < deadline,
                        "the TERM handler must run after CONT"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                };
                ensure!(log, status.code() == Some(17), "TERM handler ran: {status}");
                ensure!(
                    log,
                    neighbor.0.try_wait().map_err(|e| e.to_string())?.is_none(),
                    "excluded neighbor alive"
                );
                // `RetirementState::Complete` requires `guard.members_complete()`,
                // which is `!members_lost` -- and `remember_where` sets
                // `members_lost` the moment `list()` answers `Listing::Partial`,
                // which a `hidepid` `/proc` always does (`proc_restricted()`).
                // Nothing ever clears the flag, so on the CI runners'
                // `hidepid=invisible` mounts `Complete` is unreachable by
                // construction. Everything this test is really about -- that
                // CONT delivers the pending TERM, that the handler ran, and that
                // the excluded neighbour was left alone -- is asserted above and
                // runs on every host; here the honest assertion is the reason the
                // conclusion is out of reach, not the conclusion.
                #[cfg(target_os = "linux")]
                if crate::walk::proc_restricted() {
                    ensure!(
                        log,
                        !guard.members_complete(),
                        "a hidepid /proc is why retirement cannot complete"
                    );
                    return Ok(());
                }
                let state =
                    retirement.step(&mut walker, &mut guard, |candidate| candidate.pid() == pid);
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
    #[serial_test::parallel(process_state)]
    fn retirement_filtered_force_kills_only_selected_descendants() {
        use std::os::unix::process::ExitStatusExt;
        logged(
            "retirement_filtered_force_kills_only_selected_descendants",
            |log| {
                let mut child = OwnedChild(Command::new("python3").args(["-c",
                "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); signal.pause()"
            ]).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?);
                let mut neighbor = bystander()?;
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
                retirement.step(&mut walker, &mut guard, |candidate| candidate.pid() == pid);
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

    /// The graceful signal of a retirement is marked as one of a stop sent to
    /// every member (`walk::TREE_SIGNAL`), so a forwarding launcher in the
    /// tree does not pass a second copy on to its child.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn retirement_marks_its_graceful_signal_as_tree_wide() {
        logged("retirement_marks_its_graceful_signal_as_tree_wide", |log| {
            let mut ready = [0; 2];
            let mut report = [0; 2];
            // SAFETY: pipe2 into valid arrays.
            unsafe {
                ensure!(
                    log,
                    libc::pipe2(ready.as_mut_ptr(), libc::O_CLOEXEC) == 0,
                    "pipe"
                );
                ensure!(
                    log,
                    libc::pipe2(report.as_mut_ptr(), libc::O_CLOEXEC) == 0,
                    "pipe"
                );
            }
            // SAFETY: the child makes async-signal-safe calls only.
            let pid = unsafe { libc::fork() };
            ensure!(log, pid >= 0, "fork");
            if pid == 0 {
                // SAFETY: async-signal-safe calls on prepared data.
                unsafe {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&mut set);
                    libc::sigaddset(&mut set, libc::SIGTERM);
                    libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                    libc::write(ready[1], b"r".as_ptr().cast(), 1);
                    let mut info: libc::siginfo_t = std::mem::zeroed();
                    libc::sigwaitinfo(&set, &mut info);
                    let fields: [usize; 3] = [
                        info.si_code as usize,
                        info.si_pid() as usize,
                        info.si_value().sival_ptr as usize,
                    ];
                    libc::write(
                        report[1],
                        fields.as_ptr().cast(),
                        std::mem::size_of_val(&fields),
                    );
                    libc::_exit(0);
                }
            }
            let mut fields = [0usize; 3];
            // SAFETY: reads into valid buffers from our pipes.
            unsafe {
                libc::close(ready[1]);
                libc::close(report[1]);
                let mut byte = [0u8; 1];
                ensure!(
                    log,
                    libc::read(ready[0], byte.as_mut_ptr().cast(), 1) == 1,
                    "child ready"
                );
            }
            let me = std::process::id() as i32;
            let mut guard =
                Guard::new(me, start_time(me).ok_or("caller identity")?).ok_or("guard")?;
            let mut walker = Walker::with_capacity(64);
            let mut retirement =
                Retirement::new(Duration::from_secs(5), Duration::from_secs(1), false);
            let state = retirement.step(&mut walker, &mut guard, |entry| entry.pid() == pid);
            log.line(format!(
                "step: {state:?}, terminated: {:?}",
                retirement.terminated()
            ));
            // SAFETY: as above; then reap our own child.
            let read = unsafe {
                let read = libc::read(
                    report[0],
                    fields.as_mut_ptr().cast(),
                    std::mem::size_of_val(&fields),
                );
                libc::close(ready[0]);
                libc::close(report[0]);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
                read
            };
            ensure!(
                log,
                read == std::mem::size_of_val(&fields) as isize,
                "child reported: {read}"
            );
            log.line(format!(
                "si_code={} si_pid={} si_value={:#x}",
                fields[0] as i32, fields[1], fields[2]
            ));
            ensure!(log, fields[0] as i32 == libc::SI_QUEUE, "queued");
            ensure!(log, fields[1] as i32 == me, "sent by this process");
            ensure!(
                log,
                fields[2] == crate::walk::TREE_SIGNAL,
                "marked tree-wide"
            );
            Ok(())
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn session_adoption_and_signal_deferral_restore_prior_state() {
        logged(
            "session_adoption_and_signal_deferral_restore_prior_state",
            |log| {
                const ROLE: &str = "AH_CONTAIN_SCOPED_STATE_TEST";
                if std::env::var_os(ROLE).is_none() {
                    let name = "session_adoption_and_signal_deferral_restore_prior_state";
                    let (status, output) = crate::test_log::rerun(
                        module_path!(),
                        name,
                        &[(ROLE, std::ffi::OsStr::new("child"))],
                        Duration::from_secs(10),
                    )?;
                    log.line(&output);
                    ensure!(
                        log,
                        status.is_some_and(|status| status.success()),
                        "scoped process state restored: {status:?}"
                    );
                    let judged = crate::test_log::ran_exactly_once(&output, module_path!(), name);
                    ensure!(
                        log,
                        judged.is_ok(),
                        "the re-run did not run exactly `{name}` once: {judged:?}"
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
                    let signals =
                        crate::deferral::DeferredSignals::new().map_err(|e| e.to_string())?;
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
