// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`ReapOnDrop`]: a [`std::process::Child`] that is reaped, not leaked, when
//! its handle is dropped.
//!
//! On Unix a child that exits stays a zombie until its parent waits for it,
//! and `std::process::Child` never waits on drop. A short-lived `ah` command
//! never notices, because its exit hands every child to `init`. A long-lived
//! one does: the daemon, a session viewer, the desktop MCP server and every
//! launcher keep each helper they started and dropped as a zombie until they
//! exit themselves — one per key press, per VM session, per remote-view host,
//! per failed daemon start-up attempt (`specs/Auto-Daemonization.md` §
//! "Reaping what a long-lived process spawns").
//!
//! The rule this type implements, for every long-lived `ah` process:
//!
//! 1. A process reaps what it spawns. A helper whose exit nobody needs to
//!    observe is spawned into a [`ReapOnDrop`] (or wrapped in one right after
//!    the spawn), and dropping that handle is how it is let go.
//! 2. Dropping the handle neither kills the child nor blocks the caller: a
//!    child that has not been reaped yet is handed to a small dedicated thread
//!    that waits for it, so the child's life stays its own.
//! 3. Once the handle is dropped that thread owns the pid. Nothing else in the
//!    process may `waitpid` it: such a call races the thread and may find it
//!    already reaped (`ECHILD`). Code that only knows the pid — a registry
//!    entry, a cancel sentinel — may signal it, never wait for it.
//!
//! A caller that needs the exit status keeps the handle and uses it as the
//! [`std::process::Child`] it dereferences to (`try_wait`, `wait`, `kill`); a
//! child it has already reaped through the handle is not handed to the thread.
//!
//! Two alternatives were not taken. A double fork, which makes the helper a
//! child of `init`, would hand back the pid of the intermediate process rather
//! than the helper's, and callers persist and signal the helper's pid. A
//! `SIGCHLD` handler calling `waitpid(-1)` would reap every child of the
//! process, including the agent and tool children whose exit statuses `std`
//! and Tokio `Child` handles elsewhere wait for.
//!
//! On non-Unix targets there is no zombie state, and dropping the handle only
//! closes it, exactly as dropping the [`std::process::Child`] would.

use std::process::{Child, Command};

/// A child process that is reaped when its handle is dropped. See the
/// [module documentation](self) for the rule it implements.
#[derive(Debug)]
pub struct ReapOnDrop {
    /// Always `Some` until [`Drop`] takes it.
    child: Option<Child>,
}

impl ReapOnDrop {
    /// Take ownership of an already spawned child.
    pub fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    /// Spawn `command` and wrap the child.
    pub fn spawn(command: &mut Command) -> std::io::Result<Self> {
        command.spawn().map(Self::new)
    }
}

impl From<Child> for ReapOnDrop {
    fn from(child: Child) -> Self {
        Self::new(child)
    }
}

impl std::ops::Deref for ReapOnDrop {
    type Target = Child;

    // The `Option` is emptied only by `Drop`, after which no reference to
    // `self` can exist, so the invariant cannot be observed broken here.
    #[allow(clippy::expect_used)]
    fn deref(&self) -> &Self::Target {
        self.child.as_ref().expect("ReapOnDrop holds its child until dropped")
    }
}

impl std::ops::DerefMut for ReapOnDrop {
    #[allow(clippy::expect_used)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.child.as_mut().expect("ReapOnDrop holds its child until dropped")
    }
}

/// Stack for a reaper thread, which only calls `waitpid` and, on failure, logs
/// one line. Far below the 2 MiB default because a long-lived process may hold
/// one per helper that is still running.
#[cfg(unix)]
const REAPER_THREAD_STACK_BYTES: usize = 256 * 1024;

#[cfg(unix)]
impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let pid = child.id();
        match child.try_wait() {
            // Exited and reaped now, or reaped earlier by the caller (std keeps
            // the status, so this is not a second `waitpid`).
            Ok(Some(_)) => return,
            Ok(None) => {}
            // Not ours to wait for any more (`ECHILD`): nothing is left to reap.
            Err(error) => {
                tracing::debug!(pid, %error, "child cannot be polled; not reaping it");
                return;
            }
        }
        let reaper = std::thread::Builder::new()
            .name(format!("ah-reap-{pid}"))
            .stack_size(REAPER_THREAD_STACK_BYTES)
            .spawn(move || {
                if let Err(error) = child.wait() {
                    tracing::debug!(pid, %error, "waiting for a dropped child failed");
                }
            });
        if let Err(error) = reaper {
            // The child keeps running; only its exit status is lost, and it
            // stays a zombie from its exit until this process exits.
            tracing::warn!(
                pid,
                %error,
                "could not start a thread to reap a dropped child; it will remain a \
                 zombie after it exits until this process exits"
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    /// How long a check waits for a state the kernel reaches promptly (an
    /// exit, a reap); only a broken handle ever exhausts it.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// The state letter of `/proc/<pid>/stat` (proc(5), field 3: `Z` for a
    /// zombie), or `None` once no process has the pid (it was reaped). The
    /// command name may hold spaces, so the fields are counted after its `)`.
    fn state(pid: u32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?.1.split_whitespace().next()?.chars().next()
    }

    /// Wait until `pid`'s state satisfies `reached`, or fail naming `what`.
    fn wait_for(pid: u32, what: &str, reached: impl Fn(Option<char>) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !reached(state(pid)) {
            assert!(
                Instant::now() < deadline,
                "pid {pid}: {what} did not happen within {PATIENCE:?} (state {:?})",
                state(pid)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A child that exited and was never waited for is a zombie; dropping its
    /// handle reaps it, so it does not stay one until this process exits.
    #[test]
    // Exclusive: a test that reaps any child of this process
    // (`waitpid(-1)`) must not take the zombie this one waits on.
    #[serial_test::serial(process_state)]
    fn dropping_the_handle_of_an_exited_child_reaps_it() {
        let child =
            ReapOnDrop::spawn(Command::new("true").stdin(Stdio::null()).stdout(Stdio::null()))
                .expect("spawn true");
        let pid = child.id();
        wait_for(pid, "the exit", |state| state == Some('Z'));
        drop(child);
        wait_for(pid, "the reap", |state| state.is_none());
    }

    /// Dropping the handle of a running child neither kills it nor waits for
    /// it: the child keeps running on its own, and once it exits it is reaped
    /// (by the handle's reaper thread) rather than left a zombie.
    #[test]
    // Exclusive: a test that reaps any child of this process
    // (`waitpid(-1)`) must not take the zombie this one waits on.
    #[serial_test::serial(process_state)]
    fn a_child_dropped_while_running_keeps_running_and_is_reaped_when_it_exits() {
        let mut child = ReapOnDrop::spawn(
            // Runs until its stdin is closed.
            Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()),
        )
        .expect("spawn cat");
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("the child's stdin");
        drop(child);
        // Still running, and still reading what it is sent: the drop
        // returned without killing it.
        stdin.write_all(b"still here\n").expect("the child still reads its stdin");
        let running = state(pid);
        assert!(
            matches!(running, Some(state) if state != 'Z'),
            "pid {pid} was ended by the drop (state {running:?})"
        );
        // Its end of input ends it; the reaper thread then reaps it.
        drop(stdin);
        wait_for(pid, "the exit and reap", |state| state.is_none());
    }
}
