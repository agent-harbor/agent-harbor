// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process groups ACP agents run in, and their retirement when the
//! process that started them is told to terminate.
//!
//! [`crate::agent_init::spawn_and_initialize`] starts every ACP agent as the
//! leader of a process group of its own. ACP binaries are frequently
//! distribution wrappers (npm launchers, shell scripts, Bubblewrap) whose
//! payload outlives, or reparents away from, the direct child; a signal to
//! the group still reaches all of it, and the session's own stop and
//! end-of-turn cleanup rely on that (`crate::acp_session`).
//!
//! The same isolation hides the agent from everything that stops the process
//! that started it. Whoever ends an ACP client signals *that* process's group
//! or session: the server executor's retirement of the launch's process group
//! (`ah_core::agent_executor`), the recorder's termination of its PTY child's
//! group, the hang-up a closed PTY sends to its foreground group. None of
//! them includes the agent's group, so an ACP client killed by one of those
//! signals left its agent running, reparented to init and still holding the
//! session's workspace and credentials, after the session was reported
//! stopped or cancelled (`specs/REST-Service/API.md` § "Task-level Pause /
//! Resume / Stop").
//!
//! Hence two pieces:
//!
//! * a [`ProcessGroupRegistry`] that every agent group is spawned through
//!   ([`ProcessGroupRegistry::spawn`]) and stays registered in for as long
//!   as its owner keeps the [`ProcessGroupRegistration`] (an ACP session
//!   keeps it with its agent's process handle);
//! * [`retire_agents_on_termination_signals`], which a process whose job is
//!   to run ACP agents (`ah tui acp-client`, and `ah agent start` when it
//!   runs the ACP session itself) calls once at
//!   startup: a `SIGTERM`, `SIGHUP` or `SIGINT` then first retires every
//!   registered group — `SIGTERM`, at most [`TERMINATION_GRACE`] for the
//!   leaders to exit, then `SIGKILL` — and only then ends the process with
//!   the signal's default action, exactly as it ended before.
//!
//! A daemon that hosts ACP agents does not install the signal handling: it
//! owns its own shutdown and hot-upgrade lifecycle. The ACP access point
//! (`ah agent access-point`, `ah server start`) keeps each adapter's
//! registration with the adapter and retires the adapter's group itself on
//! every orderly stop and when the adapter goes idle; a [`watchdog`] it
//! starts in each adapter's group retires the group when the access point is
//! killed (`specs/ACP.md` § "Adapter Process Lifetime"). The shared process
//! pool releases its registrations at once, and no signal retires its groups.
//!
//! Windows has no process groups. There the executor contains the whole
//! launch in a Job object, which the agent inherits and which is retired with
//! the launch; nothing is registered and the signal handling is a no-op.
//!
//! # Identity
//!
//! A process-group ID is the leader's PID, and a PID is recycled once its
//! process has been reaped. A registered group is therefore signalled only
//! while its leader is this process's own child that has not been reaped
//! (`waitid(…, WNOWAIT)` proves it without reaping): until then the PID, and
//! so the group's ID, cannot name anything else. A group whose leader was
//! already reaped belongs to the code that reaped it (the session's stop and
//! end-of-turn cleanup signal the group right after) and is skipped here.

use std::time::Duration;

/// How long the leaders of the agent groups get to act on `SIGTERM` before
/// their groups are killed, when this process is told to terminate.
///
/// The process that delivers the termination escalates on its own: the
/// recorder kills the members of its PTY child's group two seconds after
/// `SIGTERM`, and the server executor kills the launch's process group two
/// seconds after it (`AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT`). The agents'
/// retirement has to finish well inside that window, or this process is
/// killed before it can send the `SIGKILL` that a busy or `SIGTERM`-ignoring
/// agent needs.
pub const TERMINATION_GRACE: Duration = Duration::from_secs(1);

/// How long an ACP access point's adapter gets to exit on its own once its
/// standard input has closed, before its group is sent `SIGTERM`
/// (`specs/ACP.md` § "Adapter Process Lifetime"). Adapters that end their
/// sessions on end of input (`claude-agent-acp` 0.52.0 took 0.5 s) are not
/// signalled at all.
pub const INPUT_CLOSE_GRACE: Duration = Duration::from_secs(2);

/// The longest an adapter group's retirement takes once it begins:
/// [`INPUT_CLOSE_GRACE`], then [`TERMINATION_GRACE`], then `SIGKILL`.
pub const RETIREMENT_BOUND: Duration =
    Duration::from_secs(INPUT_CLOSE_GRACE.as_secs() + TERMINATION_GRACE.as_secs());

#[cfg(unix)]
pub mod watchdog;

#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
mod unix {
    use super::TERMINATION_GRACE;
    use std::io;
    use std::os::unix::process::CommandExt as _;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;
    use tokio::process::{Child, Command};

    /// How often the leaders are polled while they are given their grace.
    const POLL_INTERVAL: Duration = Duration::from_millis(20);

    /// The process groups of the agents this process started.
    ///
    /// Production code uses the process-wide [`global`] registry; an instance
    /// of its own exists so a test can exercise retirement without touching
    /// it.
    #[derive(Debug, Default)]
    pub struct ProcessGroupRegistry {
        state: Mutex<RegistryState>,
    }

    #[derive(Debug, Default)]
    struct RegistryState {
        /// Set once retirement began: no agent may be started after it, or it
        /// would outlive this process.
        retiring: bool,
        /// Leader PIDs, which are also the group IDs.
        groups: Vec<libc::pid_t>,
    }

    /// The registration of one agent group; dropping it unregisters the
    /// group (it does not signal it).
    #[derive(Debug)]
    pub struct ProcessGroupRegistration {
        registry: &'static ProcessGroupRegistry,
        group: libc::pid_t,
    }

    impl ProcessGroupRegistration {
        /// The group's ID: its leader's PID.
        pub fn group_id(&self) -> libc::pid_t {
            self.group
        }

        /// Whether the group's leader is still running (this process's own
        /// unreaped child that has not exited).
        pub fn leader_running(&self) -> bool {
            leader_running(self.group)
        }

        /// Retire this one group as [`ProcessGroupRegistry::retire_all`]
        /// retires every group: `SIGTERM`, at most `grace` for the leader to
        /// exit, then `SIGKILL`. Whether the group was signalled; a group
        /// whose leader was already reaped is not (module documentation,
        /// § Identity).
        pub async fn retire(&self, grace: Duration) -> bool {
            retire_groups(&[self.group], grace).await == 1
        }
    }

    impl Drop for ProcessGroupRegistration {
        fn drop(&mut self) {
            let mut state = self.registry.lock();
            if let Some(index) = state.groups.iter().position(|group| *group == self.group) {
                state.groups.swap_remove(index);
            }
        }
    }

    /// The process-wide registry every ACP agent is spawned through.
    pub fn global() -> &'static ProcessGroupRegistry {
        static GLOBAL: ProcessGroupRegistry = ProcessGroupRegistry::new();
        &GLOBAL
    }

    impl ProcessGroupRegistry {
        /// An empty registry.
        pub const fn new() -> Self {
            Self {
                state: Mutex::new(RegistryState {
                    retiring: false,
                    groups: Vec::new(),
                }),
            }
        }

        fn lock(&self) -> MutexGuard<'_, RegistryState> {
            // The state stays consistent whatever panicked while holding it.
            self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// Spawn `command` as the leader of a new process group and register
        /// the group.
        ///
        /// The registry is locked across the spawn, so a retirement that
        /// begins concurrently either sees the new group or has already
        /// refused it: there is no moment at which an agent runs unregistered.
        ///
        /// # Errors
        ///
        /// The spawn's own error, or [`io::ErrorKind::Interrupted`] once this
        /// process has begun retiring its agents, when nothing is started.
        pub fn spawn(
            &'static self,
            command: &mut Command,
        ) -> io::Result<(Child, ProcessGroupRegistration)> {
            command.as_std_mut().process_group(0);
            let mut state = self.lock();
            if state.retiring {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "this process is terminating; no agent is started",
                ));
            }
            let child = command.spawn()?;
            let group = child
                .id()
                .and_then(|pid| libc::pid_t::try_from(pid).ok())
                .ok_or_else(|| io::Error::other("the spawned agent has no process ID"))?;
            state.groups.push(group);
            Ok((
                child,
                ProcessGroupRegistration {
                    registry: self,
                    group,
                },
            ))
        }

        /// Retire every registered group: `SIGTERM` to each, at most `grace`
        /// for their leaders to exit, then `SIGKILL` to each. From the moment
        /// this is called no agent can be spawned through this registry.
        ///
        /// Returns the number of groups that were signalled. A member that
        /// left its group (`setsid`, `setpgid`) is not reached; that is the
        /// limit of a process-group boundary (`specs/Agent-Anti-Halting.md`
        /// § "Platform Capability Tiers").
        pub async fn retire_all(&self, grace: Duration) -> usize {
            let groups = {
                let mut state = self.lock();
                state.retiring = true;
                state.groups.clone()
            };
            retire_groups(&groups, grace).await
        }
    }

    /// `SIGTERM` to each of `groups`, at most `grace` for their leaders to
    /// exit, then `SIGKILL` to each; the number signalled.
    async fn retire_groups(groups: &[libc::pid_t], grace: Duration) -> usize {
        let signalled =
            groups.iter().filter(|group| signal_owned_group(**group, libc::SIGTERM)).count();
        let deadline = tokio::time::Instant::now() + grace;
        while groups.iter().any(|group| leader_running(*group))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        // Unconditionally: a leader that exited may have left a payload in
        // its group, busy or ignoring SIGTERM.
        for group in groups {
            signal_owned_group(*group, libc::SIGKILL);
        }
        signalled
    }

    /// Whether `leader` is this process's own child that has not been reaped,
    /// and whether it is still running: `(owned, running)`.
    fn leader_state(leader: libc::pid_t) -> (bool, bool) {
        // SAFETY: siginfo_t is plain data; waitid with WNOWAIT reaps nothing.
        // Linux and Darwin both support WNOWAIT:
        // https://man7.org/linux/man-pages/man2/waitid.2.html
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                leader as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            return (false, false);
        }
        // WNOHANG with nothing waitable leaves si_pid zero (zeroed above).
        // SAFETY: waitid filled (or left zeroed) the structure.
        (true, unsafe { info.si_pid() } == 0)
    }

    fn leader_running(leader: libc::pid_t) -> bool {
        leader_state(leader).1
    }

    /// Signal the group led by `leader` if it is still this process's to
    /// signal (see the module documentation); whether it was signalled.
    fn signal_owned_group(leader: libc::pid_t, signal: libc::c_int) -> bool {
        if leader <= 1 || !leader_state(leader).0 {
            return false;
        }
        // SAFETY: the group is led by this process's unreaped child (checked
        // above), so its ID names no other group. A group whose members have
        // all exited answers ESRCH (Linux) or EPERM (Darwin, for zombies
        // only): either way there is nothing left to signal.
        unsafe { libc::kill(-leader, signal) == 0 }
    }

    /// Retire every agent group of this process when it is told to
    /// terminate, then terminate it with the signal's default action.
    ///
    /// Listens for `SIGTERM`, `SIGHUP` and `SIGINT` on the current Tokio
    /// runtime (call it from within one, once, before starting an agent). A
    /// signal this process inherited as ignored (`nohup`, a background job's
    /// `SIGINT`) stays ignored. Only a process whose purpose is running its
    /// agents may call this: the signals no longer end it until its agents
    /// are retired, and then always end it.
    ///
    /// # Errors
    ///
    /// Installing a signal listener failed; that signal keeps its previous
    /// disposition, and the others are handled.
    pub fn retire_agents_on_termination_signals() -> io::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::signal::unix::{SignalKind, signal};

        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if INSTALLED.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        // A listener, once installed, keeps the signal from its default
        // action for the life of the process; so every listener that was
        // installed is watched, even when another failed.
        let mut listeners = Vec::new();
        let mut failure = None;
        for (kind, number) in [
            (SignalKind::terminate(), libc::SIGTERM),
            (SignalKind::hangup(), libc::SIGHUP),
            (SignalKind::interrupt(), libc::SIGINT),
        ] {
            let installed = inherited_ignored(number).and_then(|ignored| {
                if ignored {
                    Ok(None)
                } else {
                    signal(kind).map(Some)
                }
            });
            match installed {
                Ok(Some(listener)) => listeners.push((listener, number)),
                Ok(None) => {}
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if !listeners.is_empty() {
            tokio::spawn(async move {
                let received = std::future::poll_fn(|cx| {
                    for (listener, number) in &mut listeners {
                        if listener.poll_recv(cx).is_ready() {
                            return std::task::Poll::Ready(*number);
                        }
                    }
                    std::task::Poll::Pending
                })
                .await;
                let retired = global().retire_all(TERMINATION_GRACE).await;
                tracing::info!(
                    signal = received,
                    retired_groups = retired,
                    "Retired the ACP agent process groups before terminating"
                );
                terminate_with_default_action(received);
            });
        }
        failure.map_or(Ok(()), Err)
    }

    /// Whether `signal`'s disposition, as this process inherited it, is to be
    /// ignored (`nohup`'s `SIGHUP`, a background job's `SIGINT`). A process
    /// that installs a listener for a signal should first check this and
    /// leave an inherited `SIG_IGN` alone.
    ///
    /// # Errors
    ///
    /// Querying the disposition failed.
    pub fn inherited_ignored(signal: libc::c_int) -> io::Result<bool> {
        // SAFETY: a null new action only queries the current one.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(action.sa_sigaction == libc::SIG_IGN)
    }

    /// End this process as `signal`'s default action would have, so whoever
    /// sent it observes the same termination it always did.
    fn terminate_with_default_action(signal: libc::c_int) -> ! {
        // SAFETY: restoring the default action and raising the signal; its
        // default action for SIGTERM, SIGHUP and SIGINT terminates the process.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        // Only reached if the signal is blocked on this thread.
        std::process::exit(128 + signal)
    }

    #[cfg(test)]
    mod tests {
        //! Real processes, no mocks: a shell agent that never reads its input
        //! and ignores `SIGTERM`, `SIGHUP` and `SIGINT`, with a helper busy
        //! in a long "tool call" in its group. Each test uses a registry of
        //! its own, so the process-wide one is never put into retirement.

        use super::*;
        use std::path::Path;
        use std::time::Instant;

        fn leaked_registry() -> &'static ProcessGroupRegistry {
            Box::leak(Box::new(ProcessGroupRegistry::new()))
        }

        /// Whether `pid` is a running process: a zombie (its new parent may
        /// not have reaped it yet) does not run.
        fn exists(pid: libc::pid_t) -> bool {
            #[cfg(target_os = "linux")]
            {
                std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                    stat.rsplit_once(") ")
                        .and_then(|(_, fields)| fields.chars().next())
                        .is_some_and(|state| state != 'Z' && state != 'X')
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                // Darwin refuses to signal a zombie (ESRCH).
                // SAFETY: signal 0 only probes.
                let signalled = unsafe { libc::kill(pid, 0) } == 0;
                signalled || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
            }
        }

        async fn read_pid(path: &Path) -> libc::pid_t {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(pid) =
                    std::fs::read_to_string(path).ok().and_then(|text| text.trim().parse().ok())
                {
                    return pid;
                }
                assert!(
                    Instant::now() < deadline,
                    "{} never appeared",
                    path.display()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// A stubborn agent: ignores the polite signals, never reads stdin,
        /// and leaves a busy helper in its group.
        fn stubborn_agent(dir: &Path) -> Command {
            let helper = dir.join("helper.pid");
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(format!(
                    "trap '' TERM HUP INT; \
                     /bin/sh -c 'echo $$ > \"{}\"; while :; do sleep 1; done' & \
                     while :; do sleep 1; done",
                    helper.display()
                ))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            command
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn retirement_kills_a_busy_group_that_ignores_term_and_end_of_input() {
            let dir = tempfile::tempdir().expect("temp dir");
            let registry = leaked_registry();
            let (mut child, registration) =
                registry.spawn(&mut stubborn_agent(dir.path())).expect("spawn the agent");
            let leader = registration.group_id();
            let helper = read_pid(&dir.path().join("helper.pid")).await;
            // SAFETY: getpgid only reads process metadata.
            assert_eq!(
                unsafe { libc::getpgid(helper) },
                leader,
                "the helper is in the group"
            );
            assert_eq!(
                unsafe { libc::getpgid(leader) },
                leader,
                "the agent leads its group"
            );

            // End of input does not stop it: the agent never reads it.
            drop(child.stdin.take());
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(
                child.try_wait().expect("inspect the agent").is_none() && exists(helper),
                "negative control: the agent outlived the end of its input"
            );

            let started = Instant::now();
            let signalled = registry.retire_all(Duration::from_millis(300)).await;
            assert_eq!(signalled, 1, "the registered group was signalled");
            let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .expect("the agent leader exited")
                .expect("reap the agent leader");
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(status.signal(), Some(libc::SIGKILL), "SIGTERM was ignored");
            let deadline = Instant::now() + Duration::from_secs(5);
            while exists(helper) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !exists(helper),
                "the busy helper in the agent's group was killed"
            );
            assert!(
                started.elapsed() >= Duration::from_millis(300),
                "the agent was given its grace before the kill"
            );
            drop(registration);
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn retiring_one_registration_kills_only_its_group() {
            let dir = tempfile::tempdir().expect("temp dir");
            let other_dir = tempfile::tempdir().expect("temp dir");
            let registry = leaked_registry();
            let (mut child, registration) =
                registry.spawn(&mut stubborn_agent(dir.path())).expect("spawn the agent");
            let (mut other, other_registration) =
                registry.spawn(&mut stubborn_agent(other_dir.path())).expect("spawn another");
            let helper = read_pid(&dir.path().join("helper.pid")).await;
            let other_helper = read_pid(&other_dir.path().join("helper.pid")).await;

            assert!(registration.leader_running(), "the leader runs");
            assert!(
                registration.retire(Duration::from_millis(200)).await,
                "signalled"
            );
            tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .expect("the agent leader exited")
                .expect("reap the agent leader");
            let deadline = Instant::now() + Duration::from_secs(5);
            while exists(helper) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!exists(helper), "the retired group's helper was killed");
            assert!(
                other.try_wait().expect("inspect").is_none() && exists(other_helper),
                "the other group was left alone"
            );
            assert!(
                !registration.retire(Duration::from_millis(10)).await,
                "a reaped leader's group is not signalled again"
            );
            assert!(other_registration.retire(Duration::from_millis(10)).await);
            other.wait().await.expect("reap the other agent");
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn an_agent_exiting_on_term_is_not_kept_waiting() {
            let registry = leaked_registry();
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg("while :; do sleep 1; done")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            let (mut child, _registration) = registry.spawn(&mut command).expect("spawn");
            let started = Instant::now();
            registry.retire_all(Duration::from_secs(10)).await;
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "retirement ended as soon as the leader exited"
            );
            use std::os::unix::process::ExitStatusExt as _;
            let status = child.wait().await.expect("reap");
            assert_eq!(status.signal(), Some(libc::SIGTERM));
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn no_agent_starts_once_retirement_began() {
            let registry = leaked_registry();
            assert_eq!(registry.retire_all(Duration::from_millis(10)).await, 0);
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg("exit 0");
            let error = registry.spawn(&mut command).expect_err("a spawn after retirement");
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_reaped_leaders_group_is_not_signalled() {
            let registry = leaked_registry();
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg("exit 0");
            let (mut child, registration) = registry.spawn(&mut command).expect("spawn");
            child.wait().await.expect("reap");
            // Its PID may now name another process; nothing is signalled.
            assert!(!signal_owned_group(registration.group_id(), 0));
            assert_eq!(registry.retire_all(Duration::from_millis(10)).await, 0);
        }

        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn dropping_the_registration_unregisters_the_group() {
            let registry = leaked_registry();
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg("while :; do sleep 1; done")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            let (mut child, registration) = registry.spawn(&mut command).expect("spawn");
            drop(registration);
            assert_eq!(registry.retire_all(Duration::from_millis(10)).await, 0);
            assert!(
                child.try_wait().expect("inspect").is_none(),
                "an unregistered agent runs on"
            );
            child.kill().await.expect("kill");
        }
    }
}

/// On Windows the agent runs inside its launch's Job object, which is retired
/// with the launch; there is nothing for this process to do.
#[cfg(not(unix))]
pub fn retire_agents_on_termination_signals() -> std::io::Result<()> {
    Ok(())
}
