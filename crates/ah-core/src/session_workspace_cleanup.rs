// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local task manager's workspace-removal obligations
//! (`specs/FS-Snapshots/Git-Based-Snapshots.md` § Cleanup, "Task session
//! worktrees").
//!
//! `GenericLocalTaskManager::prepare_session` materializes a task session's
//! working copy through `ah branch create`. For the Git provider that is a
//! worktree registered in the user's repository, and nothing but the task
//! manager knows it belongs to the session: `ah branch create` is told the
//! workspace is session-owned, so the branch catalog never lists it, and a Git
//! worktree has no owner-liveness worker the way a ZFS closure has
//! (`ah agent workspace run-owned`). The task manager therefore owes its
//! removal, and this module is that obligation:
//!
//! - [`SessionWorkspaceLifecycle::record`] writes it **before** the prepared
//!   session is handed to the launcher (write-ahead, into
//!   `session_workspace_cleanups`); a launch whose obligation cannot be
//!   recorded is rolled back rather than started.
//! - [`SessionWorkspaceLifecycle::release_at_session_end`] discharges it when
//!   the session reaches a terminal state — the recorder's exit report or its
//!   disconnect — and before that state is published, so an observer of the
//!   terminal state can rely on the worktree being gone.
//! - [`SessionWorkspaceLifecycle::reconcile`] finishes what a crash or a
//!   daemon restart interrupted: every recorded obligation whose session is
//!   not live is discharged on startup, after the daemon has decided which
//!   sessions still have a recorder.
//!
//! Only a task manager that outlives the sessions it prepares records the
//! obligation durably ([`SessionWorkspaceLifecycle::disable_durable_records`]
//! for the others): a durable record is finished by the next daemon start,
//! whose live-session view is its own recorder's, so a record left by a
//! short-lived launcher on a private recorder socket (`ah task`'s in-process
//! task manager) would have the daemon remove a worktree whose session it
//! cannot see — possibly while the agent still runs in it.
//!
//! The removal itself is `ah agent workspace cleanup`, run as a subprocess the
//! way `ah branch create` was: the snapshot providers live in
//! `ah-fs-snapshots`, which depends on this crate.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::WorkspacePrepareOutput;
use ah_local_db::{
    NewSessionWorkspaceCleanup, SessionWorkspaceCleanup, SessionWorkspaceCleanupStore,
};

use crate::db::DatabaseManager;

/// Whether a workspace with this `provider` and `cleanup_token` is a Git
/// worktree owned by the session that prepared it — a `worktree`, `isolated`
/// or `cow-overlay` launch materialized by the Git provider — as opposed to a
/// reused branch worktree (`git:reuse:`), which outlives the session, or to
/// another provider's workspace, whose lifetime has an owner of its own.
pub fn is_session_owned_git_worktree(provider: &str, cleanup_token: &str) -> bool {
    provider == "git"
        && (cleanup_token.starts_with("git:worktree:") || cleanup_token.starts_with("git:branch:"))
}

/// Remove `workspace` with the production cleanup command,
/// `ah agent workspace cleanup --cleanup-token <token> --exec-path <path>`.
/// A workspace without a token (an in-place or disabled-provider one) has
/// nothing to remove.
pub(crate) async fn cleanup_workspace_with_ah(
    ah_path: &Path,
    workspace: &WorkspacePrepareOutput,
) -> Result<(), String> {
    let Some(cleanup_token) = workspace.cleanup_token.as_deref() else {
        return Ok(());
    };
    if cleanup_token.is_empty() {
        return Ok(());
    }
    let output = tokio::process::Command::new(ah_path)
        .args([
            "agent",
            "workspace",
            "cleanup",
            "--cleanup-token",
            cleanup_token,
            "--exec-path",
            &workspace.exec_path.to_string_lossy(),
        ])
        .output()
        .await
        .map_err(|error| format!("Failed to execute workspace cleanup: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Workspace cleanup failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// The `ah` executable the cleanup subprocess runs, resolved only once there
/// is a workspace to remove: a task manager with nothing to remove must not
/// fail because it cannot locate `ah`.
fn cleanup_executable() -> Result<PathBuf, String> {
    crate::agent_executor::ah_full_path()
        .map(PathBuf::from)
        .map_err(|error| format!("Failed to get ah path: {error}"))
}

/// Whether the task manager owes `workspace`'s removal at session end.
fn owes_removal(workspace: &WorkspacePrepareOutput) -> bool {
    workspace
        .cleanup_token
        .as_deref()
        .is_some_and(|token| is_session_owned_git_worktree(&workspace.provider, token))
}

/// The recorded obligation as the workspace the task manager prepared, so the
/// same cleanup runs whether the record came from this process's memory or
/// from the database.
fn workspace_of_record(record: &SessionWorkspaceCleanup) -> WorkspacePrepareOutput {
    WorkspacePrepareOutput {
        exec_path: record.exec_path.clone(),
        working_copy: record.working_copy.clone(),
        provider: record.provider.clone(),
        cleanup_token: Some(record.cleanup_token.clone()),
        task_branch: None,
        branch_id: None,
        interpose: None,
        skipped_hooks: Vec::new(),
    }
}

/// The task manager's prepared workspaces and their removal obligations.
///
/// Cheap to clone: every clone shares the same in-memory map and database, so
/// the per-connection recorder handlers can discharge the obligations the
/// `prepare_session` path recorded.
#[derive(Clone)]
pub(crate) struct SessionWorkspaceLifecycle {
    db: DatabaseManager,
    /// Whether obligations are written to the database (see the module doc).
    durable: bool,
    /// The workspaces this task-manager instance prepared, by session id. The
    /// in-memory copy of the durable record, plus the workspaces no durable
    /// record is kept for (another provider's: their lifetime is owned
    /// elsewhere, but an explicit `cleanup_arena_workspace` may still remove
    /// them).
    prepared: Arc<Mutex<HashMap<String, WorkspacePrepareOutput>>>,
}

impl SessionWorkspaceLifecycle {
    /// A lifecycle that records every obligation durably: for a task manager
    /// that outlives its sessions.
    pub(crate) fn new(db: DatabaseManager) -> Self {
        Self {
            db,
            durable: true,
            prepared: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Keep obligations in memory only: for a task manager that exits before
    /// its sessions end and whose sessions no daemon can see (module doc).
    /// Such a manager removes nothing at session end it did not live to see,
    /// and leaves nothing for a daemon start to remove either.
    pub(crate) fn disable_durable_records(&mut self) {
        self.durable = false;
    }

    fn store(&self) -> SessionWorkspaceCleanupStore<'_> {
        SessionWorkspaceCleanupStore::new(self.db.database().pool())
    }

    fn prepared_map(&self) -> std::sync::MutexGuard<'_, HashMap<String, WorkspacePrepareOutput>> {
        match self.prepared.lock() {
            Ok(guard) => guard,
            // The map holds plain data; a panic while it was held cannot have
            // left it half-updated in a way that matters more than losing the
            // obligations would.
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// The workspace this instance prepared for `session_id`, if any.
    pub(crate) fn prepared(&self, session_id: &str) -> Option<WorkspacePrepareOutput> {
        self.prepared_map().get(session_id).cloned()
    }

    /// Record that `session_id`'s workspace must be removed when the session
    /// ends. The durable record is written first and only for the workspaces
    /// this task manager owes a removal for (session-owned Git worktrees); the
    /// in-memory entry follows for every prepared workspace. An error means
    /// nothing was recorded and the caller must roll the workspace back.
    pub(crate) async fn record(
        &self,
        session_id: &str,
        workspace: &WorkspacePrepareOutput,
    ) -> Result<(), String> {
        if let Some(cleanup_token) = workspace
            .cleanup_token
            .as_deref()
            .filter(|_| self.durable && owes_removal(workspace))
        {
            self.store()
                .record(NewSessionWorkspaceCleanup {
                    session_id,
                    provider: &workspace.provider,
                    working_copy: &workspace.working_copy,
                    cleanup_token,
                    exec_path: &workspace.exec_path,
                })
                .await
                .map_err(|error| {
                    format!("failed to record the workspace cleanup obligation: {error}")
                })?;
        }
        self.prepared_map().insert(session_id.to_string(), workspace.clone());
        Ok(())
    }

    /// Roll back a workspace whose launch failed after preparation: remove it
    /// and discharge its obligation, folding the outcome into `error`, the
    /// launch failure being reported. A removal that fails keeps the record so
    /// the next reconciliation retries it.
    pub(crate) async fn rollback(
        &self,
        ah_path: &Path,
        session_id: &str,
        workspace: Option<&WorkspacePrepareOutput>,
        error: String,
    ) -> String {
        let Some(workspace) = workspace else {
            return error;
        };
        match cleanup_workspace_with_ah(ah_path, workspace).await {
            Ok(()) => {
                self.discharge(session_id).await;
                format!("{error}; prepared workspace was cleaned up")
            }
            Err(cleanup_error) => format!(
                "{error}; workspace cleanup remains retryable after rollback failure: {cleanup_error}"
            ),
        }
    }

    /// Remove `session_id`'s workspace — the one this instance prepared, or
    /// the one a recorded obligation names — and discharge the obligation.
    /// Returns whether there was a workspace to remove, so a second call is a
    /// harmless no-op. The obligation stays recorded when the removal fails.
    pub(crate) async fn release(&self, session_id: &str) -> Result<bool, String> {
        let workspace = match self.prepared(session_id) {
            Some(workspace) => Some(workspace),
            None => self
                .store()
                .get(session_id)
                .await
                .map_err(|error| format!("failed to read the workspace cleanup record: {error}"))?
                .as_ref()
                .map(workspace_of_record),
        };
        let Some(workspace) = workspace else {
            return Ok(false);
        };
        cleanup_workspace_with_ah(&cleanup_executable()?, &workspace).await?;
        self.discharge(session_id).await;
        tracing::info!(
            session_id = %session_id,
            cleanup_token = workspace.cleanup_token.as_deref().unwrap_or(""),
            "Removed the session's workspace"
        );
        Ok(true)
    }

    /// The session reached a terminal state: remove the Git worktree it owns,
    /// if it owns one. Another provider's workspace is left to its owner (a
    /// ZFS closure to `ah agent workspace run-owned`). A failure is logged at
    /// error level and keeps the obligation recorded for the next
    /// reconciliation; it never changes the session's terminal state, which
    /// the caller publishes after this returns.
    pub(crate) async fn release_at_session_end(&self, session_id: &str) {
        let Some(workspace) = self.prepared(session_id) else {
            return;
        };
        if !owes_removal(&workspace) {
            return;
        }
        if let Err(error) = self.release(session_id).await {
            tracing::error!(
                session_id = %session_id,
                workspace = %workspace.exec_path.display(),
                "Failed to remove the session's worktree at session end; \
                 the obligation stays recorded for the next reconciliation: {error}"
            );
        }
    }

    /// Finish the removals a previous task-manager process recorded and did
    /// not complete: every recorded obligation whose session is neither in
    /// `live_sessions` nor prepared by this instance is discharged. Returns
    /// how many workspaces were removed; a removal that fails is logged and
    /// its record kept.
    pub(crate) async fn reconcile(&self, live_sessions: &HashSet<String>) -> Result<usize, String> {
        if !self.durable {
            tracing::debug!("No durable workspace obligations to reconcile for this task manager");
            return Ok(0);
        }
        let records =
            self.store().list().await.map_err(|error| {
                format!("failed to list the workspace cleanup records: {error}")
            })?;
        let orphaned: Vec<SessionWorkspaceCleanup> = records
            .into_iter()
            .filter(|record| {
                !live_sessions.contains(&record.session_id)
                    && self.prepared(&record.session_id).is_none()
            })
            .collect();
        if orphaned.is_empty() {
            return Ok(0);
        }
        let ah_path = cleanup_executable()?;
        let mut removed = 0;
        for record in orphaned {
            match cleanup_workspace_with_ah(&ah_path, &workspace_of_record(&record)).await {
                Ok(()) => {
                    self.discharge(&record.session_id).await;
                    removed += 1;
                    tracing::info!(
                        session_id = %record.session_id,
                        workspace = %record.exec_path.display(),
                        "Removed the worktree of a session that ended before this task manager started"
                    );
                }
                Err(error) => tracing::error!(
                    session_id = %record.session_id,
                    workspace = %record.exec_path.display(),
                    "Failed to remove the worktree of an ended session; \
                     the obligation stays recorded: {error}"
                ),
            }
        }
        Ok(removed)
    }

    /// Forget `session_id`'s workspace once it is gone: the in-memory entry and
    /// the durable record. A record that cannot be deleted is logged; the
    /// cleanup it names is idempotent, so a later reconciliation re-running it
    /// is harmless.
    async fn discharge(&self, session_id: &str) {
        self.prepared_map().remove(session_id);
        if let Err(error) = self.store().remove(session_id).await {
            tracing::warn!(
                session_id = %session_id,
                "Workspace removed but its cleanup record could not be deleted: {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_session_owned_git_worktree;

    #[test]
    #[serial_test::parallel(env)]
    fn only_git_worktrees_the_session_prepared_are_session_owned() {
        assert!(is_session_owned_git_worktree(
            "git",
            "git:worktree:ah_1_2_0:main"
        ));
        assert!(is_session_owned_git_worktree(
            "git",
            "git:branch:ah_1_2_0:task-7"
        ));
        // A reused branch worktree outlives the session.
        assert!(!is_session_owned_git_worktree(
            "git",
            "git:reuse:/branches/feature"
        ));
        // An in-place launch has nothing to remove.
        assert!(!is_session_owned_git_worktree("git", "git:inplace:/repo"));
        // Another provider's workspace has an owner of its own.
        assert!(!is_session_owned_git_worktree(
            "zfs",
            "zfs:cow-v2:4:snapclone"
        ));
        assert!(!is_session_owned_git_worktree(
            "zfs",
            "git:worktree:ah_1_2_0:main"
        ));
    }
}
