// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The processes an agent leaves running in its branch view.
//!
//! An agent's exit does not end its process tree: a `sleep &` in a shell, an
//! MCP server, a `git gc --auto` that detached itself all outlive it. Each of
//! them lives in the view's mount namespace, and while any process does, the
//! namespace — and the bind of the clone in it — stays alive. ZFS then refuses
//! to destroy the clone ("dataset is busy"), so a finished session would leak
//! the clone it prepared. The rule this implements is
//! `specs/Task-Resource-Management.md`, "Processes a session leaves behind".
//!
//! The mechanism is `ah_proc_contain::linux::process_tree`; this module only
//! decides what belongs to the session — every descendant of the launcher in a
//! mount namespace other than the launcher's own (the view's, or one nested
//! below it) — and when:
//!
//! - [`SessionLeftovers::adopt`], before the view starts: the launcher becomes
//!   a child subreaper for as long as the leftovers are held, so whatever the
//!   agent leaves behind is re-parented to it rather than to `init`, and
//!   starts reaping those orphans as they exit, leaving alone the one child
//!   `sandbox-core` waits for ([`SessionLeftovers::session_started`]);
//! - [`SessionLeftovers::stop`], once the agent has exited: `SIGTERM` (with
//!   `SIGCONT`), 5 s, `SIGKILL`, 5 s — cut short by a termination signal the
//!   launcher receives meanwhile, which [`TerminationHold`] records instead of
//!   dying of it.

use std::time::Duration;

use ah_proc_contain::linux::process_tree::{
    self, DeferralWatch, Escalation, MountNamespace, OrphanReaper, ProcessTree, Subreaper,
    TerminationDeferral, UserNamespace,
};

/// The launcher's termination signals (`SIGHUP`, `SIGINT`, `SIGTERM`),
/// recorded instead of acted on for as long as this lives — from before the
/// agent starts until the launcher exits. While the agent runs, `sandbox-core`
/// forwards them to it instead (its handler nests over this one); before and
/// after, a signal only makes the teardown hurry, so the launcher cannot be
/// killed halfway through stopping the agent's leftovers or removing the clone.
pub struct TerminationHold(Option<TerminationDeferral>);

impl TerminationHold {
    pub(super) fn install() -> Self {
        match TerminationDeferral::install() {
            Ok(deferral) => Self(Some(deferral)),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "cannot defer termination signals: one that arrives while the launcher \
                     tears down its branch view kills it with the default action"
                );
                Self(None)
            }
        }
    }

    /// The first termination signal received while held (and not forwarded
    /// to the agent), if any.
    pub(super) fn requested(&self) -> Option<libc::c_int> {
        self.0.as_ref().and_then(TerminationDeferral::requested)
    }

    fn watch(&self) -> Option<DeferralWatch> {
        self.0.as_ref().map(TerminationDeferral::watch)
    }
}

/// Finding and stopping what one agent session leaves in its view.
pub(super) struct SessionLeftovers {
    /// The launcher's own mount namespace; `None` when it cannot be read, in
    /// which case nothing can be told apart and nothing is stopped.
    own_namespace: Option<MountNamespace>,
    reaper: Option<OrphanReaper>,
    /// Held until the leftovers are stopped: orphans re-parented meanwhile
    /// are still found.
    adoption: Option<Subreaper>,
}

impl SessionLeftovers {
    /// Adopt the orphans of the session about to start, and reap them as they
    /// exit. Must be called before the view is started.
    pub(super) fn adopt() -> Self {
        let adoption = Subreaper::acquire()
            .map_err(|error| {
                tracing::warn!(
                    %error,
                    "cannot become a child subreaper: processes the agent leaves behind in its \
                     branch view cannot be found and stopped"
                );
            })
            .ok();
        let own_namespace = match MountNamespace::of_this_process() {
            Ok(namespace) => Some(namespace),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "cannot read this process's mount namespace: processes the agent leaves \
                     behind in its branch view cannot be told apart and are not stopped"
                );
                None
            }
        };
        // Orphans are adopted only as a subreaper. They are selected once
        // exited, when only their user namespace (the view's) still says
        // where they ran.
        let own_user_namespace = UserNamespace::of_this_process()
            .map_err(|error| {
                tracing::warn!(
                    %error,
                    "cannot read this process's user namespace: the orphans the agent leaves \
                     behind are not reaped until the launcher exits"
                );
            })
            .ok();
        let reaper = adoption.as_ref().and(own_user_namespace).and_then(|own| {
            OrphanReaper::start(
                process_tree::outside_user_namespace(own),
                process_tree::REAP_INTERVAL,
            )
            .map_err(|error| {
                tracing::warn!(
                    %error,
                    "cannot start reaping the orphans the agent leaves behind"
                );
            })
            .ok()
        });
        Self {
            own_namespace,
            reaper,
            adoption,
        }
    }

    /// The view's first child, which `sandbox-core` waits for itself, is
    /// running as `pid`; orphans are reaped from now on, never it.
    pub(super) fn session_started(&self, pid: u32) {
        if let Some(reaper) = &self.reaper {
            reaper.own_child(pid);
        }
    }

    /// Stop every descendant still inside the view, and return the PIDs that
    /// outlived both grace periods (empty when none did). Runs on a blocking
    /// thread: it can take both grace periods.
    pub(super) async fn stop(self, hold: &TerminationHold) -> Vec<u32> {
        let watch = hold.watch();
        let Self {
            own_namespace,
            reaper,
            adoption,
        } = self;
        let Some(own) = own_namespace else {
            return Vec::new();
        };
        let stopped = tokio::task::spawn_blocking(move || {
            let report = ProcessTree::of_this_process().stop(
                &process_tree::outside_mount_namespace(own),
                &escalation(),
                watch.as_ref(),
            );
            // Dropped here, on the blocking thread: it joins the reaper's.
            drop(reaper);
            drop(adoption);
            report
        })
        .await;
        let report = match stopped {
            Ok(report) => report,
            Err(error) => {
                tracing::warn!(%error, "stopping the processes left in the branch view failed");
                return Vec::new();
            }
        };
        if !report.terminated.is_empty() {
            tracing::info!(
                terminated = ?report.terminated,
                killed = ?report.killed,
                hurried = report.hurried,
                "stopped the processes the agent left in its branch view"
            );
        }
        if !report.remaining.is_empty() {
            tracing::warn!(
                pids = ?report.remaining,
                "processes the agent left in its branch view are still running after SIGKILL"
            );
        }
        report.remaining
    }
}

fn escalation() -> Escalation {
    Escalation {
        term_grace: Duration::from_secs(5),
        kill_grace: Duration::from_secs(5),
    }
}
