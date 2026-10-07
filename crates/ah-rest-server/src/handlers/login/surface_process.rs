// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process ownership for auto-provisioned login surfaces
//! (`specs/Login-Surface-Lifecycle.md`, "Process-tree teardown").
//!
//! The daemon launches `ah desktop login-session` detached from the request
//! that raised it, and must later be able to (a) tell whether it is still
//! running — the respawn-on-view decision of the heartbeat endpoint — and
//! (b) stop it *together with everything it started* when the idle reaper or a
//! terminal transition reaps the surface. The three operations below are the
//! whole contract; each platform implements them with its own containment
//! primitive:
//!
//! - **Unix** — the login-session becomes a session (and process-group) leader
//!   via `setsid(2)`, and its PID — which is then also its PGID — is recorded in
//!   the `login-pid-{id}` sidecar, so a reap works from the sidecar alone, even
//!   after a daemon restart. Reaping sends `SIGINT` (the login-session's own
//!   Ctrl-C teardown), `SIGTERM`s the host PIDs it registered, and after a short
//!   grace `SIGKILL`s the process group as the backstop.
//! - **Windows** — the login-session is started suspended inside a private,
//!   anonymous, kill-on-close Job Object (`ah_proc_contain::windows::
//!   WindowsCommandJob`, the same launcher `ah-core` uses for agent processes)
//!   and only resumed once assigned, so it and every descendant it ever starts
//!   are Job members. The daemon keeps the Job capability in memory, keyed by
//!   request id. Reaping terminates the Job — the whole tree at once, the
//!   equivalent of the Unix group `SIGKILL` but without a PGID that a
//!   descendant can leave with `setsid` — and waits for every member to be
//!   gone. Liveness is read from the retained root process object, never from a
//!   recyclable PID. Because the Job is kill-on-close, a daemon exit (crash
//!   included) stops the surface tree instead of orphaning it; the next
//!   heartbeat then finds it not alive and respawns it.
//!
//! Known Windows gap: there is no *graceful* phase. The Unix reap first lets the
//! login-session run its own Ctrl-C teardown; on Windows a console control
//! event can only reach a process that shares the sender's console, and the
//! Job launcher starts the login-session console-less (`CREATE_NO_WINDOW`).
//! `ah desktop login-session` is Linux-only today (it errors out elsewhere), so
//! nothing is lost yet; a Windows login-session will need a graceful-stop
//! channel. Recorded in agent-harbor-pm
//! `issues/2026-10-07-windows-login-surface-reap-has-no-graceful-stop-phase.md`.

/// Unix: `setsid` process group + signals (unchanged from the original
/// Login-Surface-Lifecycle implementation).
#[cfg(unix)]
mod imp {
    use std::os::unix::process::CommandExt;

    /// How long the login-session's own Ctrl-C teardown gets before the
    /// process-group `SIGKILL` backstop.
    const GRACEFUL_TEARDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

    pub(super) fn spawn(
        _request_id: &str,
        mut command: std::process::Command,
    ) -> std::io::Result<u32> {
        // Run the login-session in its OWN process group (session leader) so the
        // idle reaper and terminal teardown can reap the whole surface tree by
        // process group. setsid is async-signal-safe (the only call before exec):
        // https://man7.org/linux/man-pages/man2/setsid.2.html
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // A tokio child (not a bare `std` one) so the runtime reaps the exited
        // login-session instead of leaving a zombie behind the dropped handle.
        let child = tokio::process::Command::from(command).spawn()?;
        let pid = child
            .id()
            .ok_or_else(|| std::io::Error::other("spawned login-session reported no PID"))?;
        // Detach: the login-session outlives this request and reaps itself on
        // completion. We deliberately do not await the child here.
        drop(child);
        Ok(pid)
    }

    /// Whether a PID is still alive (signal 0 probe).
    fn pid_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    pub(super) fn is_alive(request_id: &str) -> bool {
        super::super::read_login_session_pid(request_id).is_some_and(pid_alive)
    }

    /// Graceful SIGINT to the login-session (its own Ctrl-C teardown removes the
    /// registry entry and kills its host tree), SIGTERM to the registered host
    /// PIDs, then a SIGKILL process-group backstop.
    pub(super) async fn terminate_tree(request_id: &str) {
        let login_pid = super::super::read_login_session_pid(request_id);
        if let Some(pid) = login_pid {
            // SIGINT → the login-session's graceful teardown path.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        }
        // Backstop: kill the registered host PIDs (wayvnc/noVNC) directly.
        if let Some(entry) = ah_domain_types::login_surface::load_entry(request_id) {
            for p in entry.pids {
                unsafe { libc::kill(p as libc::pid_t, libc::SIGTERM) };
            }
        }
        // Give the graceful teardown a moment, then SIGKILL the whole group.
        tokio::time::sleep(GRACEFUL_TEARDOWN_GRACE).await;
        if let Some(pid) = login_pid {
            if pid_alive(pid) {
                // Negative pid → kill the process group (session leader via setsid).
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
            }
        }
    }
}

/// Windows: a private kill-on-close Job Object per login-session.
#[cfg(windows)]
mod imp {
    use ah_proc_contain::windows::{WindowsCommandJob, WindowsCommandProcess};
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex, MutexGuard};
    use std::time::Duration;

    /// Upper bound for one Job retirement (terminate + wait for every member).
    /// `TerminateJobObject` is asynchronous, so the wait is what proves the tree
    /// is gone:
    /// <https://learn.microsoft.com/windows/win32/api/jobapi2/nf-jobapi2-terminatejobobject>
    const RETIRE_TIMEOUT: Duration = Duration::from_secs(10);

    /// Retry budget for retiring a launch that failed after the Job or the
    /// suspended root was allocated (each attempt is bounded by 100 ms).
    const FAILED_LAUNCH_RETIRE_ATTEMPTS: u32 = 50;

    /// Live login-sessions, keyed by request id. Holding the
    /// [`WindowsCommandProcess`] keeps the Job open; removing and dropping it
    /// without retiring would still close the kill-on-close Job (fail-safe).
    static SESSIONS: LazyLock<Mutex<HashMap<String, WindowsCommandProcess>>> =
        LazyLock::new(Default::default);

    fn sessions() -> MutexGuard<'static, HashMap<String, WindowsCommandProcess>> {
        // A panic while holding the lock cannot leave the map half-updated
        // (every critical section is a single insert/remove/lookup), so a
        // poisoned lock is still safe to use; refusing would leak sessions.
        SESSIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Retire a Job on a background thread so neither the request handler nor
    /// the reaper task blocks a runtime worker on Win32 waits.
    fn retire_in_background(job: WindowsCommandJob, request_id: String) {
        std::thread::spawn(move || {
            if let Err(error) = job.terminate_and_wait(RETIRE_TIMEOUT) {
                // Dropping the last capability closes the kill-on-close Job,
                // which still terminates whatever remains.
                tracing::warn!(request_id, %error, "login-session Job retirement did not confirm");
            }
        });
    }

    pub(super) fn spawn(request_id: &str, command: std::process::Command) -> std::io::Result<u32> {
        let process = match WindowsCommandJob::spawn(command) {
            Ok(process) => process,
            Err(error) => {
                // A startup failure can still own an allocated suspended process
                // or Job; it must be retired, not merely reported.
                let message = error.to_string();
                std::thread::spawn(move || {
                    for _ in 0..FAILED_LAUNCH_RETIRE_ATTEMPTS {
                        if error.retire(Duration::from_millis(100)).is_ok() {
                            return;
                        }
                    }
                    tracing::warn!(%error, "failed login-session launch did not retire");
                });
                return Err(std::io::Error::other(message));
            }
        };
        let pid = process.id();
        // A respawn replaces a previous login-session for the same request; its
        // root has exited (that is why it was respawned) but descendants may
        // remain in its Job, so retire it rather than just dropping it.
        let previous = sessions().insert(request_id.to_string(), process);
        if let Some(previous) = previous {
            retire_in_background(previous.control, request_id.to_string());
        }
        Ok(pid)
    }

    pub(super) fn is_alive(request_id: &str) -> bool {
        // `try_wait` waits on the retained root object first, so an exit code of
        // 259 (STILL_ACTIVE) from a finished process cannot read as alive.
        sessions()
            .get(request_id)
            .is_some_and(|process| matches!(process.try_wait(), Ok(None)))
    }

    /// Terminate the login-session's Job — its whole process tree, including
    /// the host processes it registered, which are Job members by construction
    /// — and wait for every member to be gone.
    pub(super) async fn terminate_tree(request_id: &str) {
        let Some(process) = sessions().remove(request_id) else {
            // Never launched by this daemon instance, or already reaped. A
            // previous daemon instance's Job died with it (kill-on-close).
            return;
        };
        // The process (and its handles) moves into the blocking task and is
        // dropped only after the retirement attempt.
        let outcome =
            tokio::task::spawn_blocking(move || process.control.terminate_and_wait(RETIRE_TIMEOUT))
                .await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(request_id, %error, "login-session Job retirement did not confirm");
            }
            Err(error) => {
                tracing::warn!(request_id, %error, "login-session Job retirement task failed");
            }
        }
    }
}

/// Launch `command` as the request's login-session, owned as a reapable
/// process tree. Returns the root PID (recorded for diagnostics and, on Unix,
/// used as the reap handle).
pub(super) fn spawn(request_id: &str, command: std::process::Command) -> std::io::Result<u32> {
    imp::spawn(request_id, command)
}

/// Whether the request's login-session root process is still running.
pub(super) fn is_alive(request_id: &str) -> bool {
    imp::is_alive(request_id)
}

/// Stop the request's login-session and everything it started. Best-effort and
/// idempotent; a request with no live login-session is a no-op.
pub(super) async fn terminate_tree(request_id: &str) {
    imp::terminate_tree(request_id).await
}
