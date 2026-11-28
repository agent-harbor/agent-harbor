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
