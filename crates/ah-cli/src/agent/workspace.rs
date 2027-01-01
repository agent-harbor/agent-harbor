// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace preparation and cleanup helpers for isolated agent execution.
//!
//! The `ah agent workspace prepare` subcommand has been removed (M17); its
//! provider-agnostic successor is `ah branch create`, which reuses the
//! [`WorkspacePrepareArgs::prepare`] core in this module to allocate the
//! isolated workspace. The retained `ah agent workspace cleanup` subcommand
//! tears such a workspace down from its cleanup token.
//!
//! When a `--task-id` is provided to `prepare`, a git branch with that name is
//! created and checked out in the prepared workspace. This ensures the agent
//! works on an isolated branch from the start, enabling easier PR creation and
//! task tracking.

use crate::tui::FsSnapshotsType;
use ah_core::starting_point_selector::{
    StartingPointSelectorMode, selector_mode, selector_repository,
};
use ah_domain_types::WorkspacePrepareOutput;
use ah_domain_types::starting_point::StorageBackend;
use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
#[cfg(test)]
use ah_local_db::ResourceIntentPlan;
use ah_local_db::{
    Database, ResourceIntent, ResourceIntentStore, ResourceProvider as LedgerProvider,
    StartingPointFilter, StartingPointRecord, StartingPointStore, TenantContext,
};
use ah_process_output::ReliableOutput;
use anyhow::Context;
use clap::{Args, Subcommand};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Workspace management commands
#[derive(Args, Clone)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommands,
}

#[derive(Subcommand, Clone)]
pub enum WorkspaceCommands {
    /// Tear down a workspace previously created via `ah branch create` using its
    /// cleanup token. Used by the daemon's `CleanupWorkspace` RPC and by
    /// any caller that retains a token from `ah branch create --json`.
    Cleanup(WorkspaceCleanupArgs),
    /// Make a workspace outlive the process that allocated it, without
    /// releasing it. Used by callers that decide, after the fact, that a
    /// workspace holds the only copy of some work (`ah review`'s
    /// `--keep-workspaces` and its teardown refusal).
    #[command(hide = true)]
    Preserve(WorkspacePreserveArgs),
    /// Internal owner-liveness worker spawned by production launch paths.
    #[command(hide = true)]
    Heartbeat(WorkspaceHeartbeatArgs),
    /// Internal ZFS session wrapper. It binds liveness to its own process and
    /// then replaces itself with the agent, preserving that process identity.
    #[command(hide = true)]
    RunOwned(WorkspaceRunOwnedArgs),
    /// Internal: finish a session subset where `ah branch exec` started it
    /// (WA3b): park, focus, deliver the cache, verify, and report the branch
    /// path and the parked set as JSON.
    #[command(hide = true)]
    FinishSubset(WorkspaceFinishSubsetArgs),
}

/// Arguments for `ah agent workspace finish-subset`.
#[derive(Args, Clone)]
pub struct WorkspaceFinishSubsetArgs {
    /// The plan the session-subset store wrote
    /// (`ah_session_subset::FinishSubsetPlan`).
    #[arg(long)]
    pub plan: PathBuf,
    /// The instance's directory, for an instance with no branch (the
    /// fallback). Without it the instance is `AH_BRANCH_PATH`, where
    /// `ah branch exec` shows the branch.
    #[arg(long)]
    pub root: Option<PathBuf>,
}

#[derive(Args, Clone)]
pub struct WorkspaceHeartbeatArgs {
    #[arg(long)]
    pub branch_id: String,
    #[arg(long)]
    pub owner_pid: u32,
    #[arg(long)]
    pub owner_start_time: u64,
    #[arg(long, default_value_t = 5)]
    pub interval_secs: u64,
    /// Optional cleanup obligation for externally spawned sessions. When the
    /// exact owner process exits, the worker executes normal ledger teardown.
    #[arg(long, requires = "exec_path")]
    pub cleanup_token: Option<String>,
    #[arg(long, requires = "cleanup_token")]
    pub exec_path: Option<PathBuf>,
}

#[derive(Args, Clone)]
pub struct WorkspaceRunOwnedArgs {
    #[arg(long)]
    pub branch_id: String,
    #[arg(long)]
    pub cleanup_token: String,
    #[arg(long)]
    pub exec_path: PathBuf,
    #[arg(last = true, required = true)]
    pub command: Vec<std::ffi::OsString>,
}

/// Arguments for workspace cleanup command.
#[derive(Args, Clone)]
pub struct WorkspaceCleanupArgs {
    /// Cleanup token returned by `ah branch create --json`.
    #[arg(long)]
    pub cleanup_token: String,

    /// Path the workspace was created at (used as a fallback when the
    /// cleanup-token prefix is unrecognized and the provider has to be
    /// auto-detected from the filesystem).
    #[arg(long)]
    pub exec_path: PathBuf,
}

/// Arguments for `ah agent workspace preserve`.
///
/// Deliberately the same two arguments as [`WorkspaceCleanupArgs`]: preserving
/// and releasing are the two answers to one question about one workspace, and a
/// caller that holds the token which could destroy it holds everything needed to
/// keep it instead.
#[derive(Args, Clone)]
pub struct WorkspacePreserveArgs {
    /// Cleanup token returned by `ah branch create --json`.
    #[arg(long)]
    pub cleanup_token: String,

    /// Path the workspace was created at.
    #[arg(long)]
    pub exec_path: PathBuf,
}

/// Arguments for workspace prepare command
#[derive(Args, Clone)]
pub struct WorkspacePrepareArgs {
    /// Working copy mode
    #[arg(long, value_enum, default_value = "isolated")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider to use
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Working directory to prepare workspace from
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Starting point mode or ID to restore before creating the writable workspace.
    ///
    /// Accepted values are `clean`, `dirty`, or a specific starting-point ID.
    /// `clean` resolves to the newest clean-build starting point for the current
    /// repository and HEAD commit. `dirty` resolves to the newest dirty starting
    /// point for the current repository.
    #[arg(long)]
    pub from_snapshot: Option<String>,

    /// Output result as JSON for scripting
    #[arg(long)]
    pub json: bool,

    /// Task ID to use as git branch name.
    ///
    /// When provided, a git branch with this name will be created and checked out
    /// in the prepared workspace. This ensures the agent works on an isolated
    /// branch from the start, enabling easier PR creation and task tracking.
    #[arg(long)]
    pub task_id: Option<String>,

    /// Base branch to create the task branch from.
    ///
    /// When provided along with `--task-id`, the new task branch will be created
    /// from this branch instead of the current HEAD. This ensures the task branch
    /// is based on the user-selected branch from the TUI, not whatever branch
    /// happens to be checked out in the repository.
    #[arg(long)]
    pub base_branch: Option<String>,
}

/// Result from the production prepare path. ZFS returns its durable intent so
/// the caller can start lifetime heartbeat only after the full handoff succeeds.
pub struct WorkspacePrepareResult {
    pub output: WorkspacePrepareOutput,
    pub zfs_intent: Option<ResourceIntent>,
}

impl WorkspaceArgs {
    pub async fn run(self, fs_snapshots: Option<FsSnapshotsType>) -> anyhow::Result<()> {
        match self.command {
            WorkspaceCommands::Cleanup(args) => args.run(fs_snapshots).await,
            WorkspaceCommands::Preserve(args) => args.run().await,
            WorkspaceCommands::Heartbeat(args) => args.run().await,
            WorkspaceCommands::RunOwned(args) => args.run().await,
            WorkspaceCommands::FinishSubset(args) => args.run(),
        }
    }
}

impl WorkspaceFinishSubsetArgs {
    /// Carry out the plan at the instance and print the report on stdout.
    ///
    /// `specs/Workspace-Repositories.md` § "Preparing a session subset",
    /// step 2: parking, verification and the cache delivery run inside the
    /// branch, so they see it where every command launched in it does
    /// (bound to it under interpose).
    pub fn run(self) -> anyhow::Result<()> {
        let root = match self.root {
            Some(root) => root,
            None => std::env::var_os(ah_session_subset::finish::ENV_BRANCH_PATH)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "finish-subset runs inside a branch (`ah branch exec`, which sets \
                         {}) or is given --root",
                        ah_session_subset::finish::ENV_BRANCH_PATH
                    )
                })?,
        };
        anyhow::ensure!(
            root.is_absolute(),
            "the instance path {} is not absolute",
            root.display()
        );
        let plan = ah_session_subset::FinishSubsetPlan::read(&self.plan)?;
        let report = ah_session_subset::finish_subset(&root, &plan, |dir, delivery| {
            ah_named_starting_points::contraction::import_session_cache(dir, delivery)
                .map_err(|error| error.to_string())
        })?;
        crate::rest_cli::write_stdout_line(serde_json::to_string(&report)?)?;
        Ok(())
    }
}

impl WorkspaceRunOwnedArgs {
    async fn run(self) -> anyhow::Result<()> {
        let heartbeat = spawn_workspace_owner_heartbeat(
            &self.branch_id,
            std::process::id(),
            Some((&self.cleanup_token, &self.exec_path)),
        )
        .await;
        if let Err(error) = heartbeat {
            WorkspaceCleanupArgs {
                cleanup_token: self.cleanup_token,
                exec_path: self.exec_path,
            }
            .run(None)
            .await
            .context("workspace heartbeat handoff failed and cleanup did not complete")?;
            return Err(error.context("workspace heartbeat handoff failed; workspace cleaned up"));
        }

        let executable = self
            .command
            .first()
            .ok_or_else(|| anyhow::anyhow!("owned workspace command must contain an executable"))?;
        let mut command = Command::new(executable);
        command.args(&self.command[1..]);

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;

            let error = command.exec();
            WorkspaceCleanupArgs {
                cleanup_token: self.cleanup_token,
                exec_path: self.exec_path,
            }
            .run(None)
            .await
            .context("owned workspace exec failed and cleanup did not complete")?;
            Err(error).context("failed to exec owned workspace agent")
        }

        #[cfg(not(unix))]
        {
            let _ = command;
            WorkspaceCleanupArgs {
                cleanup_token: self.cleanup_token,
                exec_path: self.exec_path,
            }
            .run(None)
            .await
            .context("unsupported owned ZFS workspace launch cleanup failed")?;
            anyhow::bail!("owned ZFS workspace launch requires Unix process exec support")
        }
    }
}

impl WorkspaceHeartbeatArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        use ah_local_db::ResourceIntentState;

        let interval = std::time::Duration::from_secs(self.interval_secs.max(1));
        loop {
            // One process's entry, not the host's table, every tick
            // (`ah_proc_contain::identity`, RA-M6).
            let owner_alive =
                ah_proc_contain::identity::is_same_process(self.owner_pid, self.owner_start_time);
            if !owner_alive {
                if let (Some(cleanup_token), Some(exec_path)) =
                    (self.cleanup_token.clone(), self.exec_path.clone())
                {
                    // Owner death accelerates a teardown the ledger has already
                    // authorized. It does not *decide* one: a workspace whose
                    // intent was promoted to persistent is kept because
                    // something decided it holds the only copy of some work, and
                    // this worker is the last thing standing between that
                    // decision and a `zfs destroy`.
                    match owner_death_teardown_decision(&self.branch_id).await {
                        OwnerDeathTeardown::Release => {
                            WorkspaceCleanupArgs {
                                cleanup_token,
                                exec_path,
                            }
                            .run(None)
                            .await?;
                        }
                        OwnerDeathTeardown::Preserve { reason } => {
                            tracing::info!(
                                branch_id = %self.branch_id,
                                %reason,
                                "workspace owner exited; leaving the workspace in place"
                            );
                        }
                    }
                }
                return Ok(());
            }
            match crate::agent::branch::open_branch_intent_db().await {
                Ok(db) => {
                    let store = ResourceIntentStore::new(db.pool());
                    match store.list_active(LedgerProvider::Zfs).await {
                        Ok(active) => {
                            let running: Vec<_> = active
                                .iter()
                                .filter(|intent| {
                                    intent.branch_id == self.branch_id
                                        && intent.state == ResourceIntentState::Running
                                })
                                .collect();
                            let [intent] = running.as_slice() else {
                                if running.len() > 1 {
                                    tracing::warn!(
                                        branch_id = %self.branch_id,
                                        count = running.len(),
                                        "workspace owner heartbeat found ambiguous active ZFS intents"
                                    );
                                }
                                return Ok(());
                            };
                            match store
                                .heartbeat_branch_if_intent_active(&intent.id, &self.branch_id)
                                .await
                            {
                                Ok(true) => {}
                                Ok(false) => return Ok(()),
                                Err(error) => {
                                    tracing::warn!(
                                        branch_id = %self.branch_id,
                                        error = %error,
                                        "workspace owner heartbeat write failed; retrying while owner lives"
                                    );
                                }
                            }
                        }
                        Err(error) => tracing::warn!(
                            branch_id = %self.branch_id,
                            error = %error,
                            "workspace owner heartbeat read failed; retrying while owner lives"
                        ),
                    }
                }
                Err(error) => tracing::warn!(
                    branch_id = %self.branch_id,
                    error = %error,
                    "workspace owner heartbeat ledger unavailable; retrying while owner lives"
                ),
            }
            tokio::time::sleep(interval).await;
        }
    }
}

/// What the death of a workspace's owner process authorizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OwnerDeathTeardown {
    /// The branch's durable intent is session-owned, so the obligation the
    /// worker was handed is now due: discharge it.
    Release,
    /// The workspace must be left in place.
    Preserve {
        /// Why, for the worker's log.
        reason: String,
    },
}

/// Decide from durable state alone whether owner death authorizes teardown.
///
/// Pure, and keyed on the ledger rather than on anything the dying process
/// could have told us: the promotion that protects a workspace happens *after*
/// this worker was spawned and bound to its owner, often seconds before the
/// owner exits, and the worker cannot be re-argued with. Reading the ledger at
/// the moment of death is what makes the decision reach it.
///
/// A branch with no active intent at all releases, which is the pre-existing
/// behaviour and is safe: the cleanup it then attempts refuses itself for want
/// of a matching durable intent.
pub(crate) fn owner_death_teardown_decision_for(
    branch_id: &str,
    intents: &[ResourceIntent],
) -> OwnerDeathTeardown {
    use ah_local_db::ResourceIntentState;

    let preserved: Vec<&ResourceIntent> = intents
        .iter()
        .filter(|intent| {
            intent.branch_id == branch_id
                && intent.provider == LedgerProvider::Zfs
                // `terminating` is deliberately excluded: deletion has already
                // been requested there, and a worker that refused to finish it
                // would strand the closure half-destroyed.
                && matches!(
                    intent.state,
                    ResourceIntentState::Creating | ResourceIntentState::Running
                )
                && ah_fs_snapshots::reconciler::zfs_intent_is_persistent(&intent.resource_kind)
        })
        .collect();
    match preserved.as_slice() {
        [] => OwnerDeathTeardown::Release,
        [intent, ..] => OwnerDeathTeardown::Preserve {
            reason: format!(
                "resource intent {} is {}, which only an explicit removal (`ah branch rm {branch_id}`) may reclaim",
                intent.id, intent.resource_kind
            ),
        },
    }
}

/// [`owner_death_teardown_decision_for`] with the session supervision ledger's
/// answer: while an open session obligation names the branch, the death of the
/// process that owned the workspace is not authority to destroy it.
///
/// A session-owned workspace is bound to the launcher (or the daemon that ran
/// `ah branch create`), but the session it belongs to is bound to its
/// obligation, which outlives any process: supervision recovers the session
/// into this very workspace (`specs/Agent-Session-Supervision.md` SS-2 and
/// section 3.1, rule 7). Only the obligation becoming terminal returns the
/// workspace to the ordinary owner-death rule.
pub(crate) fn owner_death_teardown_decision_with_obligation(
    branch_id: &str,
    intents: &[ResourceIntent],
    open_obligation: bool,
) -> OwnerDeathTeardown {
    if open_obligation {
        return OwnerDeathTeardown::Preserve {
            reason: format!(
                "an open session obligation names branch {branch_id}; the session is \
                 recoverable, so the death of the workspace's owner process does not release it"
            ),
        };
    }
    owner_death_teardown_decision_for(branch_id, intents)
}

/// Read the ledger and apply [`owner_death_teardown_decision_with_obligation`].
///
/// An unreadable ledger preserves. That is not timidity: destroying a workspace
/// is irreversible and may take the only copy of someone's work with it, while
/// keeping one costs disk that the reconciler reclaims on its own schedule once
/// the ledger is readable again. The cleanup this skips could not have run
/// anyway — a `zfs:` teardown opens the same ledger to find the intent that
/// authorizes it, and refuses without one.
async fn owner_death_teardown_decision(branch_id: &str) -> OwnerDeathTeardown {
    let db = match crate::agent::branch::open_branch_intent_db().await {
        Ok(db) => db,
        Err(error) => {
            return OwnerDeathTeardown::Preserve {
                reason: format!("the resource-intent ledger is unreadable ({error:#})"),
            };
        }
    };
    let store = ResourceIntentStore::new(db.pool());
    let open_obligation = match ah_local_db::SessionObligationStore::open_obligation_names_branch(
        db.pool(),
        branch_id,
    )
    .await
    {
        Ok(open) => open,
        Err(error) => {
            return OwnerDeathTeardown::Preserve {
                reason: format!(
                    "the session obligations naming this branch could not be read ({error})"
                ),
            };
        }
    };
    match store.list_for_branch(branch_id).await {
        Ok(intents) => {
            owner_death_teardown_decision_with_obligation(branch_id, &intents, open_obligation)
        }
        Err(error) => OwnerDeathTeardown::Preserve {
            reason: format!("this branch's resource intents could not be read ({error})"),
        },
    }
}

impl WorkspacePreserveArgs {
    async fn run(self) -> anyhow::Result<()> {
        match preserve_workspace_past_owner(&self.cleanup_token, &self.exec_path).await? {
            Some(intent) => {
                tracing::info!(
                    branch_id = %intent.branch_id,
                    resource_kind = %intent.resource_kind,
                    "workspace preserved past its owning process"
                );
            }
            None => tracing::info!(
                cleanup_token = %self.cleanup_token,
                "workspace needs no preservation: its lifetime is not bound to a process"
            ),
        }
        Ok(())
    }
}

/// Make a workspace survive the exit of the process that allocated it.
///
/// This exists because preservation is decided *late*. `ah branch create` has to
/// choose between a session-owned and a persistent resource intent before it
/// allocates anything, and a reviewer workspace is session-owned for good
/// reason — the overwhelmingly common case is that the run collects the work and
/// the workspace should die with the run. Whether it holds the only copy of
/// something is only knowable at teardown, by which time a detached
/// owner-liveness worker is already bound to it and will destroy it the moment
/// its owner exits. So the decision has to be written somewhere durable that
/// worker consults, which is the intent's own resource kind.
///
/// Returns `Ok(None)` when the workspace's lifetime was never bound to a process
/// in the first place — an empty token, or a git worktree, neither of which gets
/// an owner-liveness worker. Callers therefore need not know which provider
/// allocated the workspace they are keeping.
pub async fn preserve_workspace_past_owner(
    cleanup_token: &str,
    exec_path: &Path,
) -> anyhow::Result<Option<ResourceIntent>> {
    // `exec_path` is taken for symmetry with [`WorkspaceCleanupArgs`] — a caller
    // that can release a workspace can keep it with the same two values — and is
    // unused here on purpose: preservation is a ledger write, and deriving the
    // resource from the token alone is what keeps it from depending on a
    // filesystem probe of a path that may already be unreachable.
    let _ = exec_path;
    if !cleanup_token.starts_with("zfs:") {
        return Ok(None);
    }
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = ResourceIntentStore::new(db.pool());
    // The session-owned record goes *before* the promotion: from here on the
    // owner's death must not authorize the leak GC to destroy the workspace,
    // even if the persistent record below cannot be written. Without a record
    // the workspace is unattributed, which the GC never collects; and the
    // promoted ledger intent protects it from every tier as well.
    #[cfg(unix)]
    let targets = ah_fs_snapshots::zfs_cleanup_targets(cleanup_token).ok();
    #[cfg(unix)]
    if let Some(targets) = &targets {
        ah_fs_snapshots::leak_gc::forget_objects(targets);
    }
    let intent = ah_fs_snapshots::ZfsProvider::new()
        .promote_workspace_intent_to_persistent(&store, cleanup_token)
        .await
        .with_context(|| {
            format!("failed to preserve the workspace named by cleanup token {cleanup_token}")
        })?;
    // Persistent now: owner death no longer authorizes its teardown. The
    // record says so.
    #[cfg(unix)]
    if let Some(targets) = &targets {
        if let Err(error) = ah_fs_snapshots::leak_gc::register_persistent_workspace_targets(
            &intent.branch_id,
            targets,
        ) {
            tracing::warn!(
                branch_id = %intent.branch_id,
                error = %error,
                "could not record the preserved workspace for the leak GC"
            );
        }
    }
    Ok(Some(intent))
}

/// Spawn the production heartbeat worker for an exact owner process. Supplying
/// cleanup data makes owner death accelerate the normal durable teardown; the
/// reconciler remains the crash fallback if the worker itself is lost.
pub(crate) async fn spawn_workspace_owner_heartbeat(
    branch_id: &str,
    owner_pid: u32,
    cleanup: Option<(&str, &Path)>,
) -> anyhow::Result<u32> {
    let start_time = ah_proc_contain::identity::start_time(owner_pid)
        .ok_or_else(|| anyhow::anyhow!("workspace owner exited before heartbeat handoff"))?;
    let executable = std::env::current_exe().context("cannot locate ah heartbeat executable")?;
    let mut args: Vec<std::ffi::OsString> = [
        "agent",
        "workspace",
        "heartbeat",
        "--branch-id",
        branch_id,
        "--owner-pid",
        &owner_pid.to_string(),
        "--owner-start-time",
        &start_time.to_string(),
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    if let Some((cleanup_token, exec_path)) = cleanup {
        args.extend([
            "--cleanup-token".into(),
            cleanup_token.into(),
            "--exec-path".into(),
            exec_path.as_os_str().to_owned(),
        ]);
        // Leak-GC fallback for when this worker is lost too (OOM, reboot, a
        // stop of a scope it could not leave): the closure and its exact
        // owner, in the per-user owner registry. Best effort — the worker and
        // the ledger reconciler remain the primary teardown paths.
        #[cfg(unix)]
        if cleanup_token.starts_with("zfs:") {
            if let Err(error) = ah_fs_snapshots::leak_gc::register_session_workspace(
                branch_id,
                cleanup_token,
                owner_pid,
            ) {
                tracing::warn!(
                    branch_id,
                    error = %error,
                    "could not register the workspace owner for the leak GC"
                );
            }
        }
    }
    #[cfg(target_os = "linux")]
    let scope_escape = crate::sandbox::escape_delegated_scope_prefix("ah-workspace-owner");
    #[cfg(not(target_os = "linux"))]
    let scope_escape: Option<Vec<std::ffi::OsString>> = None;
    let command = owner_heartbeat_command(&executable, &args, scope_escape.as_deref());
    let mut child = tokio::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start workspace heartbeat")?;
    let child_id = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("workspace heartbeat has no process id"))?;
    tokio::spawn(async move {
        if let Err(error) = child.wait().await {
            tracing::warn!(
                child_pid = child_id,
                error = %error,
                "failed to reap workspace heartbeat worker"
            );
        }
    });
    Ok(child_id)
}

/// The owner-liveness worker's command: `executable args…`, behind
/// `scope_escape` when the owner runs in a delegated `ah sandbox` scope
/// ([`crate::sandbox::escape_delegated_scope_prefix`]), and in a session of
/// its own.
///
/// The worker is the `SIGKILL` guarantee for its owner's workspace, so it must
/// not die *with* its owner. Its own session keeps it out of the owner's
/// process group and terminal: a Ctrl-C, a closed terminal's `SIGHUP` or a
/// `kill -- -<pgid>` aimed at the owner no longer kills the worker too. The
/// scope escape keeps it out of the owner's cgroup, which a scope stop kills
/// wholesale.
fn owner_heartbeat_command(
    executable: &Path,
    args: &[std::ffi::OsString],
    scope_escape: Option<&[std::ffi::OsString]>,
) -> Command {
    let mut command = match scope_escape {
        Some([program, rest @ ..]) => {
            let mut command = Command::new(program);
            command.args(rest).arg(executable);
            command
        }
        _ => Command::new(executable),
    };
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: `setsid` is async-signal-safe; nothing else runs between
        // fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
}

impl WorkspaceCleanupArgs {
    pub async fn run(self, fs_snapshots: Option<FsSnapshotsType>) -> anyhow::Result<()> {
        self.run_with(fs_snapshots, false).await
    }

    /// [`Self::run`] for the teardown that immediately follows the session
    /// that used the workspace: a ZFS dataset still busy because the
    /// session's mount namespace is being released is waited out
    /// ([`ah_fs_snapshots::ZfsProvider::waiting_out_busy_teardown`]).
    pub async fn run_after_session(self) -> anyhow::Result<()> {
        self.run_with(None, true).await
    }

    async fn run_with(
        self,
        fs_snapshots: Option<FsSnapshotsType>,
        after_session: bool,
    ) -> anyhow::Result<()> {
        if self.cleanup_token.is_empty() {
            // Mirrors the daemon's local cleanup helper: empty token is a
            // no-op (typical of InPlace or disabled-provider workspaces).
            return Ok(());
        }

        // Pick provider by cleanup-token prefix; fall back to filesystem
        // auto-detection. This is a copy of the dispatch already used in
        // `agent/start.rs` and `sandbox.rs::cleanup_prepared_workspace`,
        // intentionally duplicated rather than refactored to avoid
        // perturbing those well-trodden paths in M13d.
        let provider: Box<dyn ah_fs_snapshots::FsSnapshotProvider> =
            if let Some(provider) = cleanup_provider_for_explicit_request(fs_snapshots)? {
                provider
            } else if self.cleanup_token.starts_with("git:") {
                Box::new(ah_fs_snapshots::GitProvider::new())
            } else if self.cleanup_token.starts_with("zfs:") {
                #[cfg(feature = "zfs")]
                {
                    Box::new(ah_fs_snapshots::ZfsProvider::new())
                }
                #[cfg(not(feature = "zfs"))]
                {
                    anyhow::bail!("ZFS provider not compiled in");
                }
            } else if self.cleanup_token.starts_with("btrfs:") {
                #[cfg(feature = "btrfs")]
                {
                    Box::new(ah_fs_snapshots::BtrfsProvider::new())
                }
                #[cfg(not(feature = "btrfs"))]
                {
                    anyhow::bail!("Btrfs provider not compiled in");
                }
            } else if self.cleanup_token.starts_with("agentharborfs:") {
                Box::new(ah_fs_snapshots::AgentHarborFsProvider::new())
            } else {
                ah_fs_snapshots::provider_for(&self.exec_path)
                    .context("Failed to auto-detect provider for cleanup")?
            };

        if self.cleanup_token.starts_with("zfs:") {
            let db = crate::agent::branch::open_branch_intent_db().await?;
            let store = ResourceIntentStore::new(db.pool());
            let zfs = ah_fs_snapshots::ZfsProvider::new();
            let zfs = if after_session {
                zfs.waiting_out_busy_teardown()
            } else {
                zfs
            };
            zfs.cleanup_workspace_after_intent(&store, &self.cleanup_token)
                .await
                .with_context(|| format!("Cleanup failed for token {}", self.cleanup_token))?;
            // The closure is gone: its owner record has nothing left to claim.
            #[cfg(unix)]
            if let Ok(targets) = ah_fs_snapshots::zfs_cleanup_targets(&self.cleanup_token) {
                ah_fs_snapshots::leak_gc::forget_objects(&targets);
            }
        } else {
            provider
                .cleanup(&self.cleanup_token)
                .with_context(|| format!("Cleanup failed for token {}", self.cleanup_token))?;
        }

        Ok(())
    }
}

#[cfg(test)]
async fn resolve_zfs_cleanup_intent(
    store: &ResourceIntentStore,
    cleanup_token: &str,
) -> anyhow::Result<ResourceIntent> {
    let targets =
        ah_fs_snapshots::zfs_cleanup_targets(cleanup_token).map_err(anyhow::Error::from)?;
    let planned_clone = targets
        .first()
        .ok_or_else(|| anyhow::anyhow!("ZFS cleanup token has no clone target"))?;
    let (_, branch_id) = planned_clone
        .rsplit_once(ah_fs_snapshots::resource_provider::zfs_identity::ZFS_BRANCH_MARKER)
        .ok_or_else(|| {
            anyhow::anyhow!("ZFS cleanup target does not contain a durable branch identity")
        })?;
    let token = format!("zfs-workspace:{branch_id}");
    let intent = store.get_by_token(&token).await?.ok_or_else(|| {
        anyhow::anyhow!("refusing ZFS cleanup without a matching resource intent")
    })?;
    authorized_zfs_cleanup_intent(std::slice::from_ref(&intent), cleanup_token)?;
    Ok(intent)
}

/// Reconstruct the only cleanup closure authorized by a durable ZFS intent.
///
/// The caller-provided transport token is never deletion authority by itself:
/// a closure intent must include its exact private origin, while a clone of a
/// retained starting-point snapshot must include only the clone. Deriving the
/// token from the immutable R1 plan prevents a truncated token from marking an
/// intent terminal while leaving its origin snapshot behind.
pub(crate) fn durable_zfs_cleanup_token(intent: &ResourceIntent) -> anyhow::Result<String> {
    ah_fs_snapshots::zfs_workspace_cleanup_token_from_intent(intent)
}

#[cfg(test)]
fn authorized_zfs_cleanup_intent<'a>(
    intents: &'a [ResourceIntent],
    cleanup_token: &str,
) -> anyhow::Result<&'a ResourceIntent> {
    let targets =
        ah_fs_snapshots::zfs_cleanup_targets(cleanup_token).map_err(anyhow::Error::from)?;
    let planned_clone = targets
        .first()
        .ok_or_else(|| anyhow::anyhow!("ZFS cleanup token has no clone target"))?;
    let matches: Vec<_> = intents
        .iter()
        .filter(|intent| {
            intent.planned_name == *planned_clone
                && durable_zfs_cleanup_token(intent).is_ok_and(|expected| expected == cleanup_token)
                && (intent.resource_identity.is_none()
                    || intent.resource_identity.as_deref() == Some(planned_clone.as_str()))
        })
        .collect();
    match matches.as_slice() {
        [intent] => Ok(intent),
        [] => anyhow::bail!("refusing ZFS cleanup without a matching active resource intent"),
        _ => anyhow::bail!("refusing ambiguous ZFS cleanup authorization"),
    }
}

fn cleanup_provider_for_explicit_request(
    fs_snapshots: Option<FsSnapshotsType>,
) -> anyhow::Result<Option<Box<dyn ah_fs_snapshots::FsSnapshotProvider>>> {
    let Some(fs_snapshots) = fs_snapshots else {
        return Ok(None);
    };

    let provider: Box<dyn ah_fs_snapshots::FsSnapshotProvider> = match fs_snapshots {
        FsSnapshotsType::Auto | FsSnapshotsType::Disable => return Ok(None),
        FsSnapshotsType::Git => Box::new(ah_fs_snapshots::GitProvider::new()),
        FsSnapshotsType::Zfs => {
            #[cfg(feature = "zfs")]
            {
                Box::new(ah_fs_snapshots::ZfsProvider::new())
            }
            #[cfg(not(feature = "zfs"))]
            {
                anyhow::bail!("ZFS provider not compiled in");
            }
        }
        FsSnapshotsType::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                Box::new(ah_fs_snapshots::BtrfsProvider::new())
            }
            #[cfg(not(feature = "btrfs"))]
            {
                anyhow::bail!("Btrfs provider not compiled in");
            }
        }
        FsSnapshotsType::AgentHarborFs | FsSnapshotsType::AgentHarborFsFuse => {
            Box::new(ah_fs_snapshots::AgentHarborFsProvider::new())
        }
        FsSnapshotsType::AgentHarborFsInterpose => {
            Box::new(ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                ah_fs_snapshots::AgentHarborFsMode::Interpose,
            ))
        }
        FsSnapshotsType::AgentHarborFsFskit => {
            Box::new(ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                ah_fs_snapshots::AgentHarborFsMode::FSKit,
            ))
        }
    };

    Ok(Some(provider))
}

impl WorkspacePrepareArgs {
    /// Provider-agnostic workspace preparation core (the former
    /// `ah agent workspace prepare` body).
    ///
    /// M17: this now returns the machine-readable [`WorkspacePrepareOutput`]
    /// (with `branch_id` left `None`) instead of printing it, so `ah branch
    /// create` can mint the branch id, record the resource obligation, run the
    /// `[branch]` lifecycle hooks, and emit the JSON/human output itself. The
    /// remaining fields (`exec_path`/`working_copy`/`provider`/`cleanup_token`/
    /// `task_branch`) are produced identically to the removed command, keeping
    /// the contract byte-compatible.
    pub async fn prepare(self) -> anyhow::Result<WorkspacePrepareOutput> {
        Ok(self.prepare_inner(None).await?.output)
    }

    /// Production branch preparation with M19 ZFS write-ahead. Every ZFS
    /// allocation commits the ownership root and exact plan before invoking a
    /// snapshot or clone command. Non-ZFS providers retain their existing path.
    pub async fn prepare_with_zfs_intent(
        self,
        branch_id: &str,
        store: &ResourceIntentStore,
    ) -> anyhow::Result<WorkspacePrepareResult> {
        self.prepare_inner(Some((branch_id, store, false))).await
    }

    /// Prepare a user-owned durable branch. Unlike a session workspace, this
    /// lifecycle is not tied to an invoking process and may only be removed by
    /// an explicit branch cleanup request.
    pub async fn prepare_with_persistent_zfs_intent(
        self,
        branch_id: &str,
        store: &ResourceIntentStore,
    ) -> anyhow::Result<WorkspacePrepareResult> {
        self.prepare_inner(Some((branch_id, store, true))).await
    }

    async fn prepare_inner(
        self,
        zfs_ledger: Option<(&str, &ResourceIntentStore, bool)>,
    ) -> anyhow::Result<WorkspacePrepareResult> {
        tracing::info!(
            "Starting workspace preparation (mode: {:?}, provider: {:?})",
            self.working_copy,
            self.fs_snapshots
        );

        if self.working_copy == WorkingCopyMode::InPlace
            && self
                .from_snapshot
                .as_deref()
                .is_some_and(from_snapshot_requires_restored_workspace)
        {
            anyhow::bail!(
                "--from-snapshot cannot be combined with --working-copy in-place; \
                 use --working-copy worktree or an isolated CoW mode"
            );
        }

        // Handle in-place mode - just output the current directory
        if self.working_copy == WorkingCopyMode::InPlace {
            let cwd = self
                .cwd
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

            tracing::info!("Using in-place workspace mode at: {}", cwd.display());

            // Create task branch if task_id is provided (with warning for in-place mode)
            let task_branch = if let Some(ref task_id) = self.task_id {
                tracing::warn!(
                    task_id = %task_id,
                    "Creating task branch in in-place mode. Note: This modifies the original repository."
                );
                match ensure_task_branch(&cwd, task_id, self.base_branch.as_deref()) {
                    Ok(()) => {
                        tracing::info!(task_id = %task_id, "Created/checked out task branch");
                        Some(task_id.clone())
                    }
                    Err(e) => {
                        tracing::error!(error = %e, task_id = %task_id, "Failed to create task branch");
                        return Err(e);
                    }
                }
            } else {
                None
            };

            return Ok(WorkspacePrepareResult {
                zfs_intent: None,
                output: WorkspacePrepareOutput {
                    exec_path: cwd.clone(),
                    working_copy: "in_place".to_string(),
                    provider: "none".to_string(),
                    cleanup_token: None,
                    task_branch,
                    branch_id: None,
                    interpose: None,
                    skipped_hooks: Vec::new(),
                },
            });
        }

        let repo_path = if let Some(ref cwd) = self.cwd {
            cwd.clone()
        } else {
            std::env::current_dir().context("Failed to get current directory")?
        };

        tracing::debug!(
            "Preparing workspace from repository path: {}",
            repo_path.display()
        );

        if let Some(ref selector) = self.from_snapshot {
            if let Some(record) = resolve_starting_point_record(selector, &repo_path).await? {
                let snapshot = snapshot_ref_from_record(&record)?;
                let provider = provider_for_snapshot_kind(&snapshot.provider)?;
                let branch_mode =
                    branch_mode_for_snapshot(snapshot.provider.clone(), self.working_copy);
                if let Some(provider) = fs_snapshots_type_for_snapshot_provider(&snapshot.provider)
                {
                    ensure_privileged_snapshot_daemon_if_needed(provider, branch_mode, &repo_path)?;
                }

                if branch_mode != self.working_copy {
                    #[allow(clippy::disallowed_methods)]
                    {
                        eprintln!(
                            "warning: starting point '{}' was created by Git; restoring with worktree mode",
                            record.id
                        );
                    }
                }

                let (workspace, pending_zfs_intent) = if matches!(
                    snapshot.provider,
                    ah_fs_snapshots::SnapshotProviderKind::Zfs
                ) {
                    let (branch_id, store, persistent) = zfs_ledger.ok_or_else(|| {
                        anyhow::anyhow!(
                            "production ZFS restore requires a durable branch intent; use `ah branch create`"
                        )
                    })?;
                    let zfs = ah_fs_snapshots::ZfsProvider::new();
                    let token = format!("zfs-workspace:{branch_id}");
                    let owner = zfs_deployment_id();
                    let plan = zfs
                        .plan_branch_from_snapshot(&snapshot, branch_id, &token, &owner)
                        .context("Failed to plan restored ZFS workspace")?;
                    let resource_kind = if persistent {
                        format!("persistent-{}", plan.resource_kind())
                    } else {
                        plan.resource_kind().to_string()
                    };
                    register_planned_zfs_workspace(branch_id, &plan.targets(), persistent);
                    let (workspace, intent) = zfs
                        .allocate_plan_after_intent_with_kind(
                            store,
                            &plan,
                            branch_mode,
                            &resource_kind,
                        )
                        .await
                        .with_context(|| {
                            format!("Failed to restore starting point '{}'", record.id)
                        })?;
                    abort_after_zfs_allocation_if_requested();
                    (workspace, Some(intent))
                } else {
                    let workspace =
                        provider.branch_from_snapshot(&snapshot, branch_mode).map_err(|e| {
                            anyhow::anyhow!(
                                "Failed to restore starting point '{}': {}",
                                record.id,
                                e
                            )
                        })?;
                    (workspace, None)
                };

                let task_branch = match (|| {
                    #[cfg(target_os = "linux")]
                    if is_native_snapshot(&workspace.provider) {
                        let repository_isolation =
                            ah_core::repository_isolation::RepositoryIsolation::discover(
                                &repo_path,
                            )?;
                        repository_isolation.check_same_filesystem()?;
                        let depth = repository_isolation
                            .cwd
                            .strip_prefix(&repository_isolation.root)?
                            .components()
                            .count();
                        let snapshot_root = workspace.exec_path.ancestors().nth(depth).context(
                            "restored snapshot cannot cover the repository's Git directory",
                        )?;
                        anyhow::ensure!(
                            repository_isolation.cwd_in(snapshot_root)? == workspace.exec_path,
                            "restored snapshot has a different repository layout"
                        );
                        repository_isolation.relocate(snapshot_root)?;
                    }
                    // `?` and `Ok` rather than the bare call: off Linux the
                    // block above is compiled out, and a closure that only
                    // forwards one call is `clippy::redundant_closure_call`.
                    let task_branch = prepare_task_branch_in_workspace(
                        &workspace,
                        self.task_id.as_deref(),
                        self.base_branch.as_deref(),
                    )?;
                    anyhow::Ok(task_branch)
                })() {
                    Ok(task_branch) => task_branch,
                    Err(error) => {
                        return Err(rollback_failed_zfs_prepare(
                            zfs_ledger,
                            pending_zfs_intent.as_ref(),
                            &workspace,
                            error,
                        )
                        .await);
                    }
                };

                let interpose = interpose_binding_output(provider.as_ref(), &workspace);
                if pending_zfs_intent.is_none() {
                    provider
                        .release_cleanup_ownership(&workspace.cleanup_token)
                        .context("Failed to transfer restored workspace cleanup ownership")?;
                }
                return Ok(WorkspacePrepareResult {
                    zfs_intent: pending_zfs_intent,
                    output: WorkspacePrepareOutput {
                        exec_path: workspace.exec_path.clone(),
                        working_copy: branch_mode.as_str().to_string(),
                        provider: format!("{:?}", workspace.provider).to_lowercase(),
                        cleanup_token: Some(workspace.cleanup_token.clone()),
                        task_branch,
                        branch_id: None,
                        interpose,
                        skipped_hooks: Vec::new(),
                    },
                });
            }
        }

        let (effective_fs_snapshots, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            self.fs_snapshots,
            self.working_copy,
            detect_best_cow_provider(&repo_path),
        );
        if effective_fs_snapshots != self.fs_snapshots {
            tracing::info!(
                requested_provider = ?self.fs_snapshots,
                effective_provider = ?effective_fs_snapshots,
                working_copy = ?self.working_copy,
                "Using provider required by requested working-copy mode"
            );
        }
        if let Some(message) = diagnostic {
            // Surface the diagnostic to stderr directly so the user sees it
            // regardless of how the CLI's tracing layer is configured. Some
            // command paths suppress warn-level output unless the user opts
            // in via `--log-level warn`, but the spec at
            // `specs/FS-Snapshots/FS-Snapshots-Overview.md:123-131`
            // promises an unconditional diagnostic when the orchestrator
            // falls back to a non-CoW provider. This is the "CLI user
            // interface output" escape hatch in
            // `specs/Logging-Guidelines.md` § "Exceptions and Escape
            // Hatches" — the diagnostic is the primary user-facing report
            // of the fallback, not internal log noise.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("warning: {message}");
            }
            tracing::warn!(
                requested_provider = ?self.fs_snapshots,
                requested_working_copy = ?self.working_copy,
                effective_provider = ?effective_fs_snapshots,
                "{message}"
            );
        }

        ensure_privileged_snapshot_daemon_if_needed(
            effective_fs_snapshots,
            self.working_copy,
            &repo_path,
        )?;

        // Select the snapshot provider based on fs_snapshots setting
        let provider: Box<dyn FsSnapshotProvider> = match effective_fs_snapshots {
            FsSnapshotsType::Git => {
                tracing::debug!("Selected Git provider");
                Box::new(ah_fs_snapshots::GitProvider::new())
            }
            FsSnapshotsType::Zfs => {
                #[cfg(feature = "zfs")]
                {
                    tracing::debug!("Selected ZFS provider");
                    Box::new(ah_fs_snapshots::ZfsProvider::new())
                }
                #[cfg(not(feature = "zfs"))]
                {
                    tracing::error!("ZFS provider not available - feature not enabled");
                    anyhow::bail!(
                        "Provider 'zfs' is not available (feature not compiled in). \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Btrfs => {
                #[cfg(feature = "btrfs")]
                {
                    tracing::debug!("Selected Btrfs provider");
                    Box::new(ah_fs_snapshots::BtrfsProvider::new())
                }
                #[cfg(not(feature = "btrfs"))]
                {
                    tracing::error!("Btrfs provider not available - feature not enabled");
                    anyhow::bail!(
                        "Provider 'btrfs' is not available (feature not compiled in). \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentHarborFs => {
                // macOS is included: `AgentHarborFsProvider` resolves `AgentHarborFsMode::Auto`
                // to the production FSKit backend there (see
                // `prepare_fskit_workspace`), which reuses the live FSKit mount and
                // creates a logical branch whose writes are CoW-isolated from the
                // host repo. This is the vehicle M14's host-native AgentHarborFS isolation
                // gate runs on macOS.
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
                {
                    tracing::debug!("Selected AgentHarborFS provider");
                    Box::new(ah_fs_snapshots::AgentHarborFsProvider::new())
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
                {
                    tracing::error!(
                        "AgentHarborFS provider not available - requires Linux/macOS/Windows"
                    );
                    anyhow::bail!(
                        "Provider 'agentharborfs' is only available on Linux/macOS/Windows. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentHarborFsFuse => {
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                {
                    tracing::debug!("Selected AgentHarborFS FUSE provider");
                    Box::new(ah_fs_snapshots::AgentHarborFsProvider::new())
                }
                #[cfg(not(any(target_os = "linux", target_os = "windows")))]
                {
                    tracing::error!(
                        "AgentHarborFS FUSE provider not available - requires Linux/Windows"
                    );
                    anyhow::bail!(
                        "Provider 'agentharborfs-fuse' is only available on Linux/Windows. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentHarborFsInterpose => {
                // Interpose mode hooks the process's filesystem syscalls
                // and forwards them to the AgentHarborFS daemon. On Linux this
                // is LD_PRELOAD; on Windows it's a Detours DLL injected
                // via DetourCreateProcessWithDllsW (agentharborfs-interpose-shim).
                // macOS has the infrastructure on paper (DYLD_INSERT_LIBRARIES)
                // but the provider plumbing isn't wired up yet, so we
                // still bail there.
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
                {
                    // macOS interpose is wired up in the provider layer
                    // (`prepare_writable_workspace` handles `AgentHarborFsMode::Interpose`
                    // via the ah-fs-snapshots daemon); the original macOS bail
                    // predates that. Requires a running AgentHarborFS interpose daemon.
                    tracing::debug!("Selected AgentHarborFS Interpose provider");
                    Box::new(
                        ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                            ah_fs_snapshots::AgentHarborFsMode::Interpose,
                        )
                        .with_path_policy(branch_isolation_path_policy()),
                    )
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
                {
                    tracing::error!("AgentHarborFS Interpose unavailable on this platform");
                    anyhow::bail!(
                        "Provider 'agentharborfs-interpose' is unavailable on this platform. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentHarborFsFskit => {
                // Explicit FSKit request. The production FSKit backend
                // (`prepare_fskit_workspace`) is what `AgentHarborFsMode::Auto`
                // already selects on macOS, so pin the mode explicitly here
                // rather than bailing — the original stub predates the FSKit
                // implementation. Requires macOS 15.4+ with the AgentHarbor
                // FSKit extension activated (the provider surfaces a clear
                // error otherwise).
                #[cfg(target_os = "macos")]
                {
                    tracing::debug!("Selected AgentHarborFS FSKit provider");
                    Box::new(ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                        ah_fs_snapshots::AgentHarborFsMode::FSKit,
                    ))
                }
                #[cfg(not(target_os = "macos"))]
                {
                    tracing::error!("AgentHarborFS FSKit is only available on macOS");
                    anyhow::bail!(
                        "Provider 'agentharborfs-fskit' is only available on macOS. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Auto => {
                tracing::debug!("Auto-detecting filesystem snapshot provider");
                match ah_fs_snapshots::provider_for(&repo_path) {
                    Ok(provider) => {
                        tracing::info!("Auto-selected provider: {:?}", provider.kind());
                        provider
                    }
                    Err(e) => {
                        tracing::error!("No filesystem snapshot provider available: {}", e);
                        return Err(e.into());
                    }
                }
            }
            FsSnapshotsType::Disable => {
                tracing::error!("Filesystem snapshots are disabled");
                anyhow::bail!("Filesystem snapshots are disabled");
            }
        };

        // A ZFS or Btrfs clone snapshots the declared workspace root; Git
        // pointers cannot widen it. Metadata must come from that same snapshot.
        // The agent's cwd is mapped back to the launch directory inside it below.
        // Every other provider snapshots the launch directory, and the Git
        // provider's worktree names its own metadata; an unusable `.git` is
        // theirs to report.
        #[cfg(target_os = "linux")]
        let repository_isolation = if is_native_snapshot(&provider.kind()) {
            let isolation =
                ah_core::repository_isolation::RepositoryIsolation::discover(&repo_path)?;
            isolation.check_same_filesystem()?;
            Some(isolation)
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let repo_path = repository_isolation
            .as_ref()
            .map_or(repo_path, |isolation| isolation.root.clone());

        // Prepare the isolated workspace
        tracing::debug!(
            "Preparing writable workspace with working copy mode: {:?}",
            self.working_copy
        );
        let (workspace, pending_zfs_intent) = if effective_fs_snapshots == FsSnapshotsType::Zfs {
            let (branch_id, store, persistent) = zfs_ledger.ok_or_else(|| {
                anyhow::anyhow!(
                    "production ZFS workspace preparation requires a durable branch intent; use `ah branch create`"
                )
            })?;
            let zfs = ah_fs_snapshots::ZfsProvider::new();
            let token = format!("zfs-workspace:{branch_id}");
            let owner = zfs_deployment_id();
            let plan = zfs
                .plan_writable_workspace(&repo_path, branch_id, &token, &owner)
                .context("Failed to plan ZFS workspace")?;
            let resource_kind = if persistent {
                format!("persistent-{}", plan.resource_kind())
            } else {
                plan.resource_kind().to_string()
            };
            register_planned_zfs_workspace(branch_id, &plan.targets(), persistent);
            let (workspace, intent) = zfs
                .allocate_plan_after_intent_with_kind(
                    store,
                    &plan,
                    self.working_copy,
                    &resource_kind,
                )
                .await
                .map_err(|error| {
                    workspace_prepare_provider_error(
                        &effective_fs_snapshots,
                        self.working_copy,
                        &ah_fs_snapshots::Error::provider(error.to_string()),
                    )
                })?;
            abort_after_zfs_allocation_if_requested();
            (workspace, Some(intent))
        } else {
            let workspace = match provider.prepare_writable_workspace(&repo_path, self.working_copy)
            {
                Ok(workspace) => {
                    tracing::info!(
                        "Successfully prepared isolated workspace at: {} (mode: {:?}, provider: {:?})",
                        workspace.exec_path.display(),
                        workspace.working_copy,
                        workspace.provider
                    );
                    workspace
                }
                Err(e) => {
                    tracing::error!("Failed to prepare isolated workspace: {}", e);
                    return Err(workspace_prepare_provider_error(
                        &effective_fs_snapshots,
                        self.working_copy,
                        &e,
                    ));
                }
            };
            (workspace, None)
        };

        #[cfg(target_os = "linux")]
        let mut workspace = workspace;
        // Validate and relocate inside the cleanup guard, before any ref/index
        // mutation. A bad snapshot is a setup failure, not an agent workspace.
        let task_branch = match (|| {
            // An in-place workspace is the live tree; it has nothing to relocate.
            #[cfg(target_os = "linux")]
            if let Some(isolation) = repository_isolation
                .as_ref()
                .filter(|_| workspace.working_copy != WorkingCopyMode::InPlace)
            {
                isolation.relocate(&workspace.exec_path)?;
                workspace.exec_path = isolation.cwd_in(&workspace.exec_path)?;
            }
            // `?` and `Ok` for the reason given at the restore path above.
            let task_branch = prepare_task_branch_in_workspace(
                &workspace,
                self.task_id.as_deref(),
                self.base_branch.as_deref(),
            )?;
            anyhow::Ok(task_branch)
        })() {
            Ok(task_branch) => task_branch,
            Err(error) => {
                return Err(rollback_failed_zfs_prepare(
                    zfs_ledger,
                    pending_zfs_intent.as_ref(),
                    &workspace,
                    error,
                )
                .await);
            }
        };

        // `WorkspacePrepareArgs::prepare` is the script-first handoff used by
        // `ah branch create`: the provider is dropped as this function
        // returns, while the reported workspace must remain usable by a later
        // process. Explicitly transfer cleanup ownership to the returned token
        // after every fallible setup step has succeeded. Providers without a
        // drop-time cleanup safety net implement this as a no-op.
        let interpose = interpose_binding_output(provider.as_ref(), &workspace);
        if pending_zfs_intent.is_none() {
            provider
                .release_cleanup_ownership(&workspace.cleanup_token)
                .context("Failed to transfer prepared workspace cleanup ownership")?;
        }
        Ok(WorkspacePrepareResult {
            zfs_intent: pending_zfs_intent,
            output: WorkspacePrepareOutput {
                exec_path: workspace.exec_path.clone(),
                working_copy: workspace.working_copy.as_str().to_string(),
                provider: format!("{:?}", workspace.provider).to_lowercase(),
                cleanup_token: Some(workspace.cleanup_token.clone()),
                task_branch,
                branch_id: None,
                interpose,
                skipped_hooks: Vec::new(),
            },
        })
    }
}

/// On Linux a ZFS or Btrfs clone captures the repository boundary
/// (Local-Sandboxing-on-Linux.md § "Repository boundary"); it clones one
/// filesystem, so metadata on another is not captured.
fn is_native_snapshot(kind: &ah_fs_snapshots::SnapshotProviderKind) -> bool {
    cfg!(target_os = "linux")
        && matches!(
            kind,
            ah_fs_snapshots::SnapshotProviderKind::Zfs
                | ah_fs_snapshots::SnapshotProviderKind::Btrfs
        )
}

fn prepare_task_branch_in_workspace(
    workspace: &ah_fs_snapshots::PreparedWorkspace,
    task_id: Option<&str>,
    base_branch: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let Some(task_id) = task_id else {
        return Ok(None);
    };
    tracing::info!(
        task_id,
        workspace_path = %workspace.exec_path.display(),
        base_branch,
        "Creating task branch in prepared workspace"
    );
    // A ZFS or Btrfs clone was relocated (`RepositoryIsolation::relocate`).
    if !matches!(
        workspace.provider,
        ah_fs_snapshots::SnapshotProviderKind::Git
    ) && !is_native_snapshot(&workspace.provider)
    {
        normalize_cloned_linked_worktree_gitdir(&workspace.exec_path)?;
    }
    ensure_task_branch(&workspace.exec_path, task_id, base_branch)?;
    Ok(Some(task_id.to_string()))
}

async fn rollback_failed_zfs_prepare(
    zfs_ledger: Option<(&str, &ResourceIntentStore, bool)>,
    intent: Option<&ResourceIntent>,
    workspace: &ah_fs_snapshots::PreparedWorkspace,
    error: anyhow::Error,
) -> anyhow::Error {
    let (Some((_branch_id, store, _persistent)), Some(intent)) = (zfs_ledger, intent) else {
        return error;
    };
    let cleanup_token = workspace.cleanup_token.clone();
    let branch_id = intent.branch_id.clone();
    let lease_id = intent.idempotency_token.clone();
    let confirm_branch_id = branch_id.clone();
    let confirm_lease_id = lease_id.clone();
    let delete_token = cleanup_token.clone();
    let confirm_token = cleanup_token;
    let cleanup = ah_fs_snapshots::run_zfs_cleanup_state_machine(
        store,
        intent,
        || async move {
            tokio::task::spawn_blocking(move || {
                ah_fs_snapshots::ZfsProvider::new()
                    .cleanup_workspace_exact(&delete_token, &branch_id, &lease_id)
                    .map_err(anyhow::Error::from)
            })
            .await
            .map_err(|worker_error| anyhow::anyhow!("ZFS rollback worker failed: {worker_error}"))?
        },
        || async move {
            tokio::task::spawn_blocking(move || {
                ah_fs_snapshots::ZfsProvider::new()
                    .confirm_workspace_absent_exact(
                        &confirm_token,
                        &confirm_branch_id,
                        &confirm_lease_id,
                    )
                    .map_err(anyhow::Error::from)
            })
            .await
            .map_err(|worker_error| {
                anyhow::anyhow!("ZFS rollback confirmation worker failed: {worker_error}")
            })?
        },
    )
    .await;
    match cleanup {
        Ok(()) => error.context("post-allocation workspace setup failed; ZFS workspace cleaned up"),
        Err(cleanup_error) => error.context(format!(
            "post-allocation workspace setup failed and ZFS cleanup remains retryable: {cleanup_error}"
        )),
    }
}

/// Write-ahead owner record for a session-owned ZFS workspace, written before
/// its snapshot and clone exist (`specs/Task-Resource-Management.md`
/// § "Owner death and the leak GC"): if this process is killed between the
/// allocation and the start of the owner-liveness worker, the leak GC still
/// finds a record naming the planned objects and their (dead) owner.
///
/// The owner is the process the workspace belongs to: this one, or — for an
/// `ah branch create` run by a launcher (`AH_BRANCH_EPHEMERAL_OWNER`) — the
/// launcher, its parent, which is also whom the worker is bound to. Best
/// effort: the registry being unavailable never fails a launch.
fn register_planned_zfs_workspace(branch_id: &str, targets: &[String], persistent: bool) {
    #[cfg(unix)]
    {
        if persistent {
            // Never collected by the GC; recorded so that it is not mistaken
            // for an unattributed leftover once it is old.
            if let Err(error) =
                ah_fs_snapshots::leak_gc::register_persistent_workspace_targets(branch_id, targets)
            {
                tracing::warn!(
                    branch_id,
                    error = %error,
                    "could not record the persistent workspace for the leak GC"
                );
            }
            return;
        }
        let owner = if std::env::var_os("AH_BRANCH_EPHEMERAL_OWNER").is_some() {
            // SAFETY: `getppid` is a thread-safe libc query.
            u32::try_from(unsafe { libc::getppid() }).unwrap_or_else(|_| std::process::id())
        } else {
            std::process::id()
        };
        if let Err(error) =
            ah_fs_snapshots::leak_gc::register_workspace_targets(branch_id, targets, owner)
        {
            tracing::warn!(
                branch_id,
                error = %error,
                "could not write the workspace's owner record for the leak GC"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = (branch_id, targets, persistent);
}

/// Test hook: `AH_TEST_ABORT_AFTER_ZFS_ALLOCATION` makes this process abort
/// (no destructor, no handler — a crash) right after a session-owned ZFS
/// workspace is allocated and before anything takes ownership of it. The
/// regression test for the write-ahead owner record drives it.
fn abort_after_zfs_allocation_if_requested() {
    if std::env::var_os("AH_TEST_ABORT_AFTER_ZFS_ALLOCATION").is_some() {
        std::process::abort();
    }
}

fn zfs_deployment_id() -> String {
    ah_domain_types::replica_ids::deployment_id_from_env()
}

#[cfg(test)]
pub(crate) async fn production_zfs_allocate_after_intent<T, F, Fut>(
    store: &ResourceIntentStore,
    plan: &ResourceIntentPlan,
    allocate: F,
) -> anyhow::Result<(T, ResourceIntent)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<(T, String)>>,
{
    ah_fs_snapshots::allocate_zfs_after_intent(store, plan, allocate).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceStartingPointSelector {
    mode: Option<StartingPointSelectorMode>,
    repository_path: PathBuf,
}

fn workspace_starting_point_selector(
    selector: &str,
    repo_path: &Path,
) -> WorkspaceStartingPointSelector {
    WorkspaceStartingPointSelector {
        mode: selector_mode(selector),
        repository_path: selector_repository(selector)
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_path.to_path_buf()),
    }
}

fn from_snapshot_requires_restored_workspace(selector: &str) -> bool {
    selector_mode(selector) != Some(StartingPointSelectorMode::Auto)
}

pub(crate) async fn resolve_starting_point_record(
    selector: &str,
    repo_path: &Path,
) -> anyhow::Result<Option<StartingPointRecord>> {
    let resolved_selector = workspace_starting_point_selector(selector, repo_path);
    if resolved_selector.mode == Some(StartingPointSelectorMode::Auto) {
        tracing::info!(
            selector,
            repository_path = %resolved_selector.repository_path.display(),
            "Explicit auto starting-point selector uses default workspace preparation"
        );
        return Ok(None);
    }

    let db = Database::open_default()
        .await
        .context("Failed to open starting-point database")?;
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    match resolved_selector.mode {
        Some(StartingPointSelectorMode::Auto) => Ok(None),
        Some(StartingPointSelectorMode::Clean) => {
            let repo_url = canonical_repo_url(&resolved_selector.repository_path)?;
            let commit = resolve_head_commit(&resolved_selector.repository_path)?;
            let mut records = store
                .find_by_commit(
                    &repo_url,
                    &commit,
                    &StartingPointFilter {
                        kind: Some("clean-build".to_string()),
                        limit: Some(1),
                    },
                )
                .await
                .context("Failed to query clean starting points")?;
            records.pop().map(Some).ok_or_else(|| {
                anyhow::anyhow!(
                    "No clean-build starting point found for {} at {}; create one with \
                     `ah starting-points create {}` before using --from-snapshot clean",
                    repo_url,
                    commit,
                    repo_url
                )
            })
        }
        Some(StartingPointSelectorMode::Dirty) => {
            let repo_url = canonical_repo_url(&resolved_selector.repository_path)?;
            let records = store
                .list_by_repo(&repo_url)
                .await
                .context("Failed to query dirty starting points")?;
            records
                .into_iter()
                .find(|record| record.kind == "dirty")
                .map(Some)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "No dirty starting point found for {}; capture one with \
                         `ah starting-points capture {}` before using --from-snapshot dirty",
                        repo_url,
                        repo_url
                    )
                })
        }
        None => store
            .get(selector)
            .await
            .with_context(|| format!("Failed to query starting point '{selector}'"))?
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("Starting point '{selector}' not found")),
    }
}

/// Resolve the `repo_url` key used to look up persisted starting points.
///
/// Delegates to [`crate::starting_points::canonical_repo_key`] so the lookup
/// spelling is identical to the one `ah starting-points create` / `capture`
/// wrote — see that function for why `std::fs::canonicalize` must not be used
/// here on Windows.
fn canonical_repo_url(repo_path: &Path) -> anyhow::Result<String> {
    crate::starting_points::canonical_repo_key(repo_path)
}

fn resolve_head_commit(repo_path: &Path) -> anyhow::Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_path)
        .reliable_output()
        .with_context(|| format!("Failed to resolve HEAD in {}", repo_path.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "Failed to resolve HEAD in {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(crate) fn snapshot_ref_from_record(
    record: &StartingPointRecord,
) -> anyhow::Result<ah_fs_snapshots::SnapshotRef> {
    let storage: StorageBackend =
        serde_json::from_str(&record.storage_json).with_context(|| {
            format!(
                "Starting point '{}' has invalid storage metadata",
                record.id
            )
        })?;
    match storage {
        StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            snapshot_meta,
        } => Ok(ah_fs_snapshots::SnapshotRef {
            id: snapshot_id,
            label: Some(record.id.clone()),
            provider: provider_kind,
            meta: snapshot_meta,
        }),
    }
}

/// The path policy of an interpose branch made by `ah branch create`: the
/// branch is filesystem isolation of its source only, not a sandbox
/// (`specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated by process
/// interposition"), so every path outside the source is the host's, readable
/// and writable as for an unbound process (a writable carve-out of `/`; the
/// workspace roots, which the provider adds, still classify first). A bound
/// process's `ah` keeps its own state (its ledger, its logs) on the host this
/// way. A sandbox started inside the branch narrows it. Children made inside
/// the branch inherit it (`branch_policy_inherited`).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn branch_isolation_path_policy() -> agentharborfs_core::PathPolicyConfig {
    agentharborfs_core::PathPolicyConfig {
        writable_carveouts: vec![std::path::PathBuf::from("/")],
        ..Default::default()
    }
}

/// The interpose binding of a prepared workspace, as `ah branch create`
/// reports and records it ([`WorkspacePrepareOutput::interpose`]): asked of
/// the provider while it still holds the workspace, before cleanup
/// ownership is handed to the token.
fn interpose_binding_output(
    provider: &dyn FsSnapshotProvider,
    workspace: &ah_fs_snapshots::PreparedWorkspace,
) -> Option<ah_domain_types::fs_snapshots::InterposeBindingOutput> {
    provider.interpose_binding(&workspace.cleanup_token).map(|binding| {
        ah_domain_types::fs_snapshots::InterposeBindingOutput {
            endpoint: binding.endpoint,
            branch_id: binding.branch_id,
        }
    })
}

pub(crate) fn provider_for_snapshot_kind(
    kind: &ah_fs_snapshots::SnapshotProviderKind,
) -> anyhow::Result<Box<dyn FsSnapshotProvider>> {
    match kind {
        ah_fs_snapshots::SnapshotProviderKind::Git => {
            Ok(Box::new(ah_fs_snapshots::GitProvider::new()))
        }
        ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs => {
            Ok(Box::new(ah_fs_snapshots::AgentHarborFsProvider::new()))
        }
        ah_fs_snapshots::SnapshotProviderKind::Zfs => {
            #[cfg(feature = "zfs")]
            {
                Ok(Box::new(ah_fs_snapshots::ZfsProvider::new()))
            }
            #[cfg(not(feature = "zfs"))]
            {
                anyhow::bail!(
                    "Starting point uses ZFS, but this binary was built without ZFS support"
                )
            }
        }
        ah_fs_snapshots::SnapshotProviderKind::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                Ok(Box::new(ah_fs_snapshots::BtrfsProvider::new()))
            }
            #[cfg(not(feature = "btrfs"))]
            {
                anyhow::bail!(
                    "Starting point uses Btrfs, but this binary was built without Btrfs support"
                )
            }
        }
        ah_fs_snapshots::SnapshotProviderKind::Auto
        | ah_fs_snapshots::SnapshotProviderKind::Disable => {
            anyhow::bail!(
                "Starting point has unsupported snapshot provider kind: {:?}",
                kind
            )
        }
    }
}

fn branch_mode_for_snapshot(
    provider_kind: ah_fs_snapshots::SnapshotProviderKind,
    requested: WorkingCopyMode,
) -> WorkingCopyMode {
    if provider_kind == ah_fs_snapshots::SnapshotProviderKind::Git
        && requested != WorkingCopyMode::Worktree
    {
        WorkingCopyMode::Worktree
    } else {
        requested
    }
}

/// Diagnostic emitted (per spec FS-Snapshots-Overview.md §"Provider Selection (Auto)"
/// point 4) when a CoW-overlay working copy is requested but no CoW-capable
/// provider is available on the host, forcing a fallback to a Git worktree.
const COW_FALLBACK_DIAGNOSTIC: &str =
    "CoW overlay requested but no CoW-capable provider available; falling back to worktree";

/// Resolve the effective fs-snapshot provider for a `workspace prepare` invocation,
/// honoring the spec rule (FS-Snapshots-Overview.md §"Provider Selection (Auto)"):
/// when CoW-overlay is requested but only Git is available the orchestrator
/// SHALL fall back to worktree mode and emit a diagnostic.
///
/// Arguments:
/// - `fs_snapshots`: the user-requested `--fs-snapshots` value
/// - `working_copy`: the user-requested `--working-copy` value
/// - `best_cow_provider`: the highest-scoring CoW-capable provider detected for
///   the host (None when only Git is available). This is injected so the
///   resolver can be tested without touching the live filesystem.
///
/// Returns `(effective_provider, Option<diagnostic_message>)`. The caller is
/// responsible for emitting the diagnostic via `tracing::warn!` so it surfaces
/// in `ah doctor` and verbose logs.
pub(crate) fn resolve_workspace_prepare_fs_snapshots(
    fs_snapshots: FsSnapshotsType,
    working_copy: WorkingCopyMode,
    best_cow_provider: Option<FsSnapshotsType>,
) -> (FsSnapshotsType, Option<&'static str>) {
    // Explicit Worktree working-copy implies the Git provider when the user
    // didn't pick one (preserves the original Auto+Worktree → Git mapping).
    if fs_snapshots == FsSnapshotsType::Auto && working_copy == WorkingCopyMode::Worktree {
        return (FsSnapshotsType::Git, None);
    }

    // Spec rule: when a CoW overlay is requested (Auto/Isolated/CowOverlay
    // working-copy) but the only available provider is Git, fall back to a
    // worktree-equivalent provider and emit a diagnostic.
    let wants_cow = matches!(
        working_copy,
        WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay | WorkingCopyMode::Worktree
    );
    let cow_unavailable = best_cow_provider.is_none();

    match (fs_snapshots, wants_cow, cow_unavailable) {
        // (Auto, Auto): pick the best CoW provider if one exists; otherwise
        // fall back to Git + diagnostic.
        (FsSnapshotsType::Auto, true, false) => (
            best_cow_provider.expect("checked is_some via !cow_unavailable"),
            None,
        ),
        (FsSnapshotsType::Auto, true, true) => {
            (FsSnapshotsType::Git, Some(COW_FALLBACK_DIAGNOSTIC))
        }

        // (Isolated/CowOverlay/Worktree + Git): user explicitly asked for Git
        // while also requesting CoW isolation. Honor the user's provider but
        // surface a diagnostic so the unmet CoW intent doesn't pass silently.
        (FsSnapshotsType::Git, true, _) if working_copy != WorkingCopyMode::Worktree => {
            (FsSnapshotsType::Git, Some(COW_FALLBACK_DIAGNOSTIC))
        }

        _ => (fs_snapshots, None),
    }
}

/// Detect the best available CoW-capable provider for the given repo path, in
/// the spec-mandated preference order (ZFS → Btrfs → AgentHarborFS). Returns `None`
/// when only Git would qualify.
///
/// Implemented by delegating to `ah_fs_snapshots::provider_for` and mapping
/// its choice back to the CLI `FsSnapshotsType` enum.
pub(crate) fn detect_best_cow_provider(repo_path: &Path) -> Option<FsSnapshotsType> {
    let provider = ah_fs_snapshots::provider_for(repo_path).ok()?;
    match provider.kind() {
        ah_fs_snapshots::SnapshotProviderKind::Zfs => Some(FsSnapshotsType::Zfs),
        ah_fs_snapshots::SnapshotProviderKind::Btrfs => Some(FsSnapshotsType::Btrfs),
        ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs => {
            Some(FsSnapshotsType::AgentHarborFs)
        }
        ah_fs_snapshots::SnapshotProviderKind::Git
        | ah_fs_snapshots::SnapshotProviderKind::Auto
        | ah_fs_snapshots::SnapshotProviderKind::Disable => None,
    }
}

// The whole ah-fs-snapshots-daemon start subsystem is Unix-only:
// `ensure_privileged_snapshot_daemon_if_needed` bails on non-unix before
// touching any of it, and the daemon binary itself is a POSIX-only sudo
// helper. Gate every constant, enum variant, struct, and trait consumed by
// that subsystem (plus the corresponding tests below) to `#[cfg(unix)]` so
// Windows clippy does not flag them as dead code.
//
// What `ah` may run to start the daemon is fixed by
// `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode" ("`ah`
// never runs a daemon start script from a repository checkout"): never a file
// of the repository being worked on, nor of any other checkout, because the
// repository is not trusted and the start runs outside the sandbox, as the
// operator and through sudo as root.

/// The explicit opt-in that lets `ah` start the per-worktree *test* daemon
/// (dev mode only) from its installed, root-owned starter. Unset, `ah` starts
/// nothing and reports the missing daemon.
#[cfg(unix)]
const FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART";

/// The install layout of a worktree's root-owned test-daemon starter: the
/// single statement of the convention `ah` trusts, read only by
/// [`installed_test_daemon_starter`].
///
/// It is relative to the filesystem root, and `{workspace-id}` stands for the
/// worktree identifier in the test daemon's socket path
/// (`/run/user/<uid>/agentharborfsd/<workspace-id>/ah-fs-snapshots-daemon`).
/// `just enable-agent-iteration-on-daemon`
/// (`scripts/manage-agent-iteration-sudoers.sh`) installs this wrapper,
/// root-owned, together with root-owned copies of the start scripts and the
/// daemon binaries and a sudoers drop-in naming exactly `<wrapper> start`. The
/// layout follows that installer: if it moves, change this constant (and the
/// spec section above) and nothing else.
#[cfg(unix)]
const INSTALLED_TEST_DAEMON_STARTER: &str =
    "usr/local/libexec/agent-harbor/iteration-{workspace-id}/ah-iteration-daemon";

/// The command that installs [`INSTALLED_TEST_DAEMON_STARTER`] and its sudoers
/// rule, run in the Agent Harbor checkout whose daemon is under test.
#[cfg(unix)]
const INSTALL_TEST_DAEMON_STARTER_COMMAND: &str = "just enable-agent-iteration-on-daemon";

/// How the production daemon is enabled: the packaged LaunchDaemon on macOS
/// (`install/README.md`), the packaged socket unit elsewhere
/// (`specs/Packaging.md`). `ah` prints it; it never runs it.
#[cfg(target_os = "macos")]
const ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND: &str = "sudo ah-fs-snapshots-daemon install";
#[cfg(all(unix, not(target_os = "macos")))]
const ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND: &str =
    "sudo systemctl enable --now ah-fs-snapshots-daemon.socket";

/// Where a `sudo` that may start the installed starter is looked for, in
/// order: fixed system locations (the NixOS setuid wrapper first), never the
/// caller's `PATH`, whose first entries in a dev shell are directories of a
/// checkout (`dev-bin`, `node_modules/.bin`).
#[cfg(unix)]
const TRUSTED_SUDO_CANDIDATES: &[&str] = &[
    "/run/wrappers/bin/sudo",
    "/usr/bin/sudo",
    "/bin/sudo",
    "/usr/local/bin/sudo",
];

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotDaemonEnsureOutcome {
    NotRequired,
    AlreadyRunning,
    Started,
}
// On non-unix hosts only the `NotRequired` outcome is ever produced; the
// caller pattern-matches without needing the two auto-start variants, so
// expose a Windows-shaped stub with the single reachable value.
#[cfg(not(unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotDaemonEnsureOutcome {
    NotRequired,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotDaemonStartOutput {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

#[cfg(unix)]
trait SnapshotDaemonController {
    fn ping(&mut self) -> Result<(), String>;

    /// Run `starter`, an installed starter [`verify_trusted_starter`] has
    /// already accepted, with its one argument `start`.
    fn start(&mut self, starter: &Path) -> anyhow::Result<SnapshotDaemonStartOutput>;

    /// Why the daemon's socket is out of this process's reach for a reason
    /// that starting a daemon would not fix -- a permission boundary in front
    /// of a socket that may well be served -- or `None` when that is not the
    /// cause.
    fn access_denied_diagnosis(&self) -> Option<String> {
        None
    }
}

/// Who must own an executable `ah` runs to start the daemon, and every
/// directory above it, and where that walk stops.
///
/// Production uses [`StarterTrust::production`] only: root (uid 0) up to `/`.
/// Nothing reads another value from the environment, a configuration file or
/// the command line, so the unit tests' policy (their own uid over a temporary
/// root, built directly in the test module) cannot be selected by a
/// production `ah`.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct StarterTrust {
    /// The filesystem root the install layout is resolved under, and the
    /// last directory the ownership walk checks.
    root: PathBuf,
    /// The only owner accepted for the starter and each directory above it.
    owner_uid: u32,
}

#[cfg(unix)]
impl StarterTrust {
    fn production() -> Self {
        Self {
            root: PathBuf::from("/"),
            owner_uid: 0,
        }
    }
}

/// Everything the daemon-start decision reads, gathered once by
/// [`ensure_privileged_snapshot_daemon_if_needed`] so the decision itself
/// ([`ensure_privileged_snapshot_daemon_with_controller`]) is a pure function
/// of it and of the controller.
#[cfg(unix)]
#[derive(Debug, Clone)]
struct SnapshotDaemonStartContext {
    /// The repository the workspace is prepared from. A starter inside it is
    /// refused even when everything else checks out.
    workspace: PathBuf,
    /// The socket the ping goes to; in dev mode its parent directory is the
    /// worktree identifier the installed starter is keyed by.
    socket_path: PathBuf,
    /// `AH_FS_SNAPSHOTS_DAEMON_SOCKET`, when set.
    socket_override: Option<String>,
    /// Whether dev mode governs this build's daemon paths
    /// (`ah_domain_types::dev_mode_applies`): the socket is the per-worktree
    /// test daemon's.
    dev_mode: bool,
    /// [`FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV`] is set.
    dev_autostart: bool,
    trust: StarterTrust,
}

fn fs_snapshots_type_for_snapshot_provider(
    provider: &ah_fs_snapshots::SnapshotProviderKind,
) -> Option<FsSnapshotsType> {
    match provider {
        ah_fs_snapshots::SnapshotProviderKind::Zfs => Some(FsSnapshotsType::Zfs),
        ah_fs_snapshots::SnapshotProviderKind::Btrfs => Some(FsSnapshotsType::Btrfs),
        _ => None,
    }
}

fn privileged_snapshot_daemon_required(
    fs_snapshots: FsSnapshotsType,
    working_copy: WorkingCopyMode,
) -> bool {
    matches!(fs_snapshots, FsSnapshotsType::Zfs | FsSnapshotsType::Btrfs)
        && matches!(
            working_copy,
            WorkingCopyMode::CowOverlay | WorkingCopyMode::Isolated
        )
}

/// Whether [`FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV`] opts in: `1` or `true`.
/// Anything else, including unset, is no.
#[cfg(unix)]
fn snapshot_daemon_dev_autostart_requested() -> bool {
    dev_autostart_opts_in(std::env::var(FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV).ok().as_deref())
}

/// The decision behind [`snapshot_daemon_dev_autostart_requested`], with the
/// variable's value passed in.
#[cfg(unix)]
fn dev_autostart_opts_in(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true")
    })
}

#[cfg(unix)]
fn snapshot_daemon_socket_override() -> Option<String> {
    std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The installed starter for the worktree `workspace_id`, under `root` (`/`
/// in production). The one place [`INSTALLED_TEST_DAEMON_STARTER`] is read.
#[cfg(unix)]
fn installed_test_daemon_starter(root: &Path, workspace_id: &str) -> PathBuf {
    root.join(INSTALLED_TEST_DAEMON_STARTER.replace("{workspace-id}", workspace_id))
}

/// Resolve `path` one component at a time, the way the kernel would, and
/// check every entry the resolution passes through: `trust.root` itself, each
/// directory below it, each symlink, each directory a symlink leads through,
/// and the file it ends at. Each must be owned by `trust.owner_uid`; each
/// directory and the file must be writable by neither group nor others (a
/// symlink's own mode means nothing). Nobody but that owner can then have put
/// the file there, redirected the path, or changed the file.
///
/// The entries are read with `lstat` before any symlink is followed. A path
/// resolved first and checked afterwards would miss the directory a symlink
/// sits in: a symlink placed in a directory another user may write could
/// redirect a trusted-looking path to any executable whose own directories
/// pass (the same rule as the root-owned installs of the sudoers rework,
/// `scripts/lib/root-owned-install.sh`, `ah_root_owned_file_ok`).
///
/// `path` must lie under `trust.root` as written, and so must every absolute
/// symlink target, relative to the resolved root; `..` may not climb above
/// it. Returns the fully resolved path, which contains no symlink, so the file
/// executed is the one checked.
#[cfg(unix)]
fn owner_only_chain(path: &Path, trust: &StarterTrust) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    /// Symlinks followed before giving up, as `MAXSYMLINKS` on Linux.
    const MAX_SYMLINK_HOPS: usize = 40;

    /// Push `relative`'s components onto `pending` so they are walked first,
    /// in order.
    fn push_front(pending: &mut Vec<std::ffi::OsString>, relative: &Path) -> Result<(), String> {
        let mut components = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(name) => components.push(name.to_os_string()),
                Component::ParentDir => components.push("..".into()),
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => {
                    return Err(format!("{} is not relative", relative.display()));
                }
            }
        }
        pending.extend(components.into_iter().rev());
        Ok(())
    }

    let entry_check = |entry: &Path, meta: &std::fs::Metadata| -> Result<(), String> {
        if meta.uid() != trust.owner_uid {
            return Err(format!(
                "{} is owned by uid {}, not uid {}",
                entry.display(),
                meta.uid(),
                trust.owner_uid
            ));
        }
        let mode = meta.mode() & 0o7777;
        if !meta.file_type().is_symlink() && mode & 0o022 != 0 {
            return Err(format!(
                "{} is writable by its group or by other users (mode {mode:04o})",
                entry.display()
            ));
        }
        Ok(())
    };

    let root = trust
        .root
        .canonicalize()
        .map_err(|err| format!("{} cannot be resolved: {err}", trust.root.display()))?;
    let relative = path
        .strip_prefix(&trust.root)
        .or_else(|_| path.strip_prefix(&root))
        .map_err(|_| format!("{} is outside {}", path.display(), root.display()))?;
    let root_meta = std::fs::symlink_metadata(&root)
        .map_err(|err| format!("{} cannot be inspected: {err}", root.display()))?;
    entry_check(&root, &root_meta)?;

    let mut pending = Vec::new();
    push_front(&mut pending, relative)?;
    let mut resolved = root.clone();
    let mut last: Option<std::fs::Metadata> = None;
    let mut hops = 0;
    while let Some(name) = pending.pop() {
        if name == ".." {
            if resolved == root {
                return Err(format!(
                    "{} climbs above {}",
                    path.display(),
                    root.display()
                ));
            }
            resolved.pop();
            last = None;
            continue;
        }
        let entry = resolved.join(&name);
        let meta = std::fs::symlink_metadata(&entry)
            .map_err(|err| format!("{} cannot be inspected: {err}", entry.display()))?;
        entry_check(&entry, &meta)?;
        if meta.file_type().is_symlink() {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(format!(
                    "{} has too many levels of symlinks",
                    path.display()
                ));
            }
            let target = std::fs::read_link(&entry)
                .map_err(|err| format!("{} cannot be read: {err}", entry.display()))?;
            if target.is_absolute() {
                let within = target.strip_prefix(&root).map_err(|_| {
                    format!(
                        "{} points at {}, outside {}",
                        entry.display(),
                        target.display(),
                        root.display()
                    )
                })?;
                resolved = root.clone();
                push_front(&mut pending, within)?;
            } else {
                push_front(&mut pending, &target)?;
            }
            last = None;
            continue;
        }
        if !pending.is_empty() && !meta.is_dir() {
            return Err(format!("{} is not a directory", entry.display()));
        }
        resolved = entry;
        last = Some(meta);
    }

    let Some(meta) = last else {
        return Err(format!("{} does not name a file", path.display()));
    };
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", resolved.display()));
    }
    if meta.mode() & 0o100 == 0 {
        return Err(format!("{} is not executable", resolved.display()));
    }
    Ok(resolved)
}

/// The nearest directory at or above `dir` that holds a `.git` entry (the
/// root of the checkout `dir` is in), looking no higher than `stop`
/// (`None`: up to `/`).
#[cfg(unix)]
fn enclosing_checkout(dir: &Path, stop: Option<&Path>) -> Option<PathBuf> {
    for ancestor in dir.ancestors() {
        if std::fs::symlink_metadata(ancestor.join(".git")).is_ok() {
            return Some(ancestor.to_path_buf());
        }
        if stop.is_some_and(|stop| ancestor == stop) {
            break;
        }
    }
    None
}

/// Why the resolved starter `canonical` lies in a checkout, or `None` when it
/// does not: inside the workspace's repository (`workspace`, or the checkout
/// enclosing it), or inside any checkout below `root`.
#[cfg(unix)]
fn starter_checkout_conflict(canonical: &Path, workspace: &Path, root: &Path) -> Option<String> {
    let workspace = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    let workspace_checkout = enclosing_checkout(&workspace, None);
    for boundary in std::iter::once(&workspace).chain(workspace_checkout.as_ref()) {
        if canonical.starts_with(boundary) {
            return Some(format!(
                "{} lies inside the workspace checkout {}",
                canonical.display(),
                boundary.display()
            ));
        }
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let checkout = enclosing_checkout(canonical.parent()?, Some(root.as_path()))?;
    Some(format!(
        "{} lies inside the checkout {}",
        canonical.display(),
        checkout.display()
    ))
}

/// Accept `starter` only when it is installed, every entry on the way to it
/// passes [`owner_only_chain`] (owned by `trust.owner_uid`, root, and
/// writable by nobody else, symlinks included), and it resolves outside every
/// checkout, the workspace's first. Returns the resolved path to run, or why
/// it is refused.
#[cfg(unix)]
fn verify_trusted_starter(
    starter: &Path,
    workspace: &Path,
    trust: &StarterTrust,
) -> Result<PathBuf, String> {
    if matches!(
        std::fs::symlink_metadata(starter),
        Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
    ) {
        return Err(format!("no starter is installed at {}", starter.display()));
    }
    let canonical = owner_only_chain(starter, trust)?;
    if let Some(conflict) = starter_checkout_conflict(&canonical, workspace, &trust.root) {
        return Err(conflict);
    }
    Ok(canonical)
}

/// A root-owned `sudo` from [`TRUSTED_SUDO_CANDIDATES`], resolved.
#[cfg(unix)]
fn trusted_sudo() -> anyhow::Result<PathBuf> {
    let candidates: Vec<PathBuf> = TRUSTED_SUDO_CANDIDATES.iter().map(PathBuf::from).collect();
    first_trusted_executable(&candidates, &StarterTrust::production())
        .map_err(|reason| anyhow::anyhow!("no root-owned sudo: {reason}"))
}

/// The first of `candidates` that exists and that [`owner_only_chain`]
/// accepts under `trust`, resolved; otherwise why none was.
#[cfg(unix)]
fn first_trusted_executable(
    candidates: &[PathBuf],
    trust: &StarterTrust,
) -> Result<PathBuf, String> {
    let mut refusals = Vec::new();
    for candidate in candidates {
        if std::fs::symlink_metadata(candidate).is_err() {
            continue;
        }
        match owner_only_chain(candidate, trust) {
            Ok(resolved) => return Ok(resolved),
            Err(reason) => refusals.push(reason),
        }
    }
    let searched = candidates
        .iter()
        .map(|candidate| candidate.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(if refusals.is_empty() {
        format!("none of {searched} exists")
    } else {
        format!("none of {searched} is trusted ({})", refusals.join("; "))
    })
}

/// Run `sudo -n -- <starter> start` from `/` and collect its output. `-n`
/// makes a missing sudoers rule a reported failure instead of a password
/// prompt in the middle of a launch; `/` keeps every checkout from being the
/// starter's working directory.
#[cfg(unix)]
fn run_starter_with_sudo(sudo: &Path, starter: &Path) -> anyhow::Result<SnapshotDaemonStartOutput> {
    let output = Command::new(sudo)
        .arg("-n")
        .arg("--")
        .arg(starter)
        .arg("start")
        .current_dir("/")
        .reliable_output()
        .with_context(|| {
            format!(
                "failed to run {} -n -- {} start",
                sudo.display(),
                starter.display()
            )
        })?;
    Ok(SnapshotDaemonStartOutput {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

#[cfg(unix)]
struct RealSnapshotDaemonController;

#[cfg(unix)]
impl SnapshotDaemonController for RealSnapshotDaemonController {
    fn ping(&mut self) -> Result<(), String> {
        ah_fs_snapshots_daemon::client::DaemonClient::new()
            .ping()
            .map_err(|err| err.to_string())
    }

    fn access_denied_diagnosis(&self) -> Option<String> {
        snapshot_daemon_access_diagnosis(Path::new(
            ah_fs_snapshots_daemon::client::DaemonClient::new().socket_path(),
        ))
    }

    /// `sudo -n -- <starter> start` with a root-owned `sudo`: the sudoers
    /// drop-in installed with the starter grants exactly that command.
    fn start(&mut self, starter: &Path) -> anyhow::Result<SnapshotDaemonStartOutput> {
        run_starter_with_sudo(&trusted_sudo()?, starter)
    }
}

/// The start context a production `ah` decides with: the environment's
/// settings and, always, [`StarterTrust::production`].
#[cfg(unix)]
fn snapshot_daemon_start_context(repo_path: &Path) -> SnapshotDaemonStartContext {
    SnapshotDaemonStartContext {
        workspace: repo_path.to_path_buf(),
        socket_path: PathBuf::from(
            ah_fs_snapshots_daemon::client::DaemonClient::new().socket_path(),
        ),
        socket_override: snapshot_daemon_socket_override(),
        dev_mode: ah_domain_types::dev_mode_applies(),
        dev_autostart: snapshot_daemon_dev_autostart_requested(),
        trust: StarterTrust::production(),
    }
}

fn ensure_privileged_snapshot_daemon_if_needed(
    fs_snapshots: FsSnapshotsType,
    working_copy: WorkingCopyMode,
    repo_path: &Path,
) -> anyhow::Result<SnapshotDaemonEnsureOutcome> {
    #[cfg(unix)]
    {
        if !privileged_snapshot_daemon_required(fs_snapshots, working_copy) {
            return Ok(SnapshotDaemonEnsureOutcome::NotRequired);
        }
        let context = snapshot_daemon_start_context(repo_path);
        let mut controller = RealSnapshotDaemonController;
        ensure_privileged_snapshot_daemon_with_controller(
            fs_snapshots,
            working_copy,
            &context,
            &mut controller,
        )
    }

    #[cfg(not(unix))]
    {
        let _ = repo_path;
        if privileged_snapshot_daemon_required(fs_snapshots, working_copy) {
            anyhow::bail!(
                "Provider '{}' requires the filesystem snapshots daemon, \
                 but automatic daemon startup is only supported on Unix hosts",
                fs_snapshots.as_config_str()
            );
        }
        Ok(SnapshotDaemonEnsureOutcome::NotRequired)
    }
}

/// Reach the daemon a ZFS/Btrfs workspace needs, or say why not.
///
/// The production daemon is never started here: it is the installed system
/// service, and a missing one is reported with the command that enables it.
/// Only the per-worktree test daemon (dev mode) is started, only on the
/// explicit [`FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV`] opt-in, and only through
/// the installed starter [`verify_trusted_starter`] accepts. Nothing in the
/// workspace, or in any other checkout, is ever run
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode").
#[cfg(unix)]
fn ensure_privileged_snapshot_daemon_with_controller<C: SnapshotDaemonController>(
    fs_snapshots: FsSnapshotsType,
    working_copy: WorkingCopyMode,
    context: &SnapshotDaemonStartContext,
    controller: &mut C,
) -> anyhow::Result<SnapshotDaemonEnsureOutcome> {
    if !privileged_snapshot_daemon_required(fs_snapshots, working_copy) {
        return Ok(SnapshotDaemonEnsureOutcome::NotRequired);
    }

    let ping_error = match controller.ping() {
        Ok(()) => return Ok(SnapshotDaemonEnsureOutcome::AlreadyRunning),
        Err(err) => {
            tracing::debug!(
                provider = fs_snapshots.as_config_str(),
                working_copy = working_copy.as_str(),
                error = %err,
                "filesystem snapshots daemon is not currently reachable"
            );
            err
        }
    };

    // Checked before every remedy below, because each of them is about
    // getting a daemon running, and a permission boundary in front of the
    // socket defeats all of them -- including the socket-activated system
    // service, which is usually already listening.
    if let Some(diagnosis) = controller.access_denied_diagnosis() {
        let origin = if context.socket_override.is_some() {
            " (the socket path comes from AH_FS_SNAPSHOTS_DAEMON_SOCKET)"
        } else {
            ""
        };
        anyhow::bail!(
            "Provider '{}' requires the privileged filesystem snapshots daemon, \
             but {diagnosis}{origin}",
            fs_snapshots.as_config_str(),
        );
    }

    if let Some(socket) = &context.socket_override {
        anyhow::bail!(
            "Provider '{}' requires the privileged filesystem snapshots daemon, \
             but AH_FS_SNAPSHOTS_DAEMON_SOCKET points at an unreachable socket: {} \
             ({ping_error}). Start the daemon at that socket, unset the override so \
             Agent Harbor can use its default daemon path, or enable the \
             ah-fs-snapshots-daemon system service",
            fs_snapshots.as_config_str(),
            socket
        );
    }

    let provider = fs_snapshots.as_config_str();
    let socket = context.socket_path.display();

    // The production daemon: the installed system service, which `ah` does
    // not start (operator decision of 2026-11-23). The dev opt-in does not
    // apply, because the only starter it trusts serves the test daemon.
    if !context.dev_mode {
        let ignored = if context.dev_autostart {
            format!(
                " ({FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV} is ignored: it applies only to \
                 the per-worktree test daemon AH_DEV_MODE=1 selects)"
            )
        } else {
            String::new()
        };
        anyhow::bail!(
            "Provider '{provider}' requires the privileged filesystem snapshots daemon, \
             which is not reachable at {socket} ({ping_error}). `ah` does not start it{ignored}: \
             enable the installed ah-fs-snapshots-daemon system service with \
             `{ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND}` (on NixOS, the services.agent-harbor \
             module). `ah` never runs a daemon start script from a repository checkout"
        );
    }

    let workspace_id = context
        .socket_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|name| ah_domain_types::workspace::is_worktree_namespace_component(name));
    let Some(workspace_id) = workspace_id else {
        anyhow::bail!(
            "Provider '{provider}' requires the per-worktree test snapshots daemon \
             (AH_DEV_MODE=1), which is not reachable at {socket} ({ping_error}). That socket \
             names no worktree identifier, so no installed starter belongs to it. Start the \
             test daemon with `just start-ah-fs-snapshots-daemon` in the Agent Harbor checkout. \
             `ah` never runs a daemon start script from a repository checkout"
        );
    };
    let starter = installed_test_daemon_starter(&context.trust.root, workspace_id);

    if !context.dev_autostart {
        anyhow::bail!(
            "Provider '{provider}' requires the per-worktree test snapshots daemon \
             (AH_DEV_MODE=1), which is not reachable at {socket} ({ping_error}). Start it with \
             `just start-ah-fs-snapshots-daemon` in the Agent Harbor checkout (the test entry \
             points select it but do not start it), or let `ah` start it by setting \
             {FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV}=1 once its root-owned starter {} is \
             installed with `{INSTALL_TEST_DAEMON_STARTER_COMMAND}`. `ah` never runs a daemon \
             start script from a repository checkout",
            starter.display()
        );
    }

    let trusted =
        verify_trusted_starter(&starter, &context.workspace, &context.trust).map_err(|reason| {
            anyhow::anyhow!(
                "Provider '{provider}' requires the per-worktree test snapshots daemon \
                 (AH_DEV_MODE=1), which is not reachable at {socket} ({ping_error}). \
                 {FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV} asks `ah` to start it, but `ah` refuses \
                 to: {reason}. It runs only a root-owned starter outside every checkout; install \
                 it with `{INSTALL_TEST_DAEMON_STARTER_COMMAND}` in the Agent Harbor checkout \
                 whose daemon you are testing"
            )
        })?;

    tracing::info!(
        provider,
        working_copy = working_copy.as_str(),
        starter = %trusted.display(),
        "starting the per-worktree test snapshots daemon from its installed starter"
    );
    let start_output = controller.start(&trusted)?;

    match controller.ping() {
        Ok(()) => Ok(SnapshotDaemonEnsureOutcome::Started),
        Err(err) => Err(snapshot_daemon_start_failure(
            fs_snapshots,
            &trusted,
            &start_output,
            &err,
        )),
    }
}

/// Why `socket` cannot be reached when the cause is a permission boundary,
/// or `None` when it is absent, inspectable, or failing some other way.
///
/// The usual case is a system-service socket whose directory admits one
/// group: `ah` cannot even `stat` the socket, so it cannot tell a served
/// socket from a missing one, and every daemon-starting remedy is wrong.
#[cfg(unix)]
fn snapshot_daemon_access_diagnosis(socket: &Path) -> Option<String> {
    use nix::unistd::{Gid, Group, User, getuid};
    use std::os::unix::fs::MetadataExt;

    match std::fs::symlink_metadata(socket) {
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {}
        _ => return None,
    }
    let dir = socket.parent()?;
    let dir_meta = std::fs::metadata(dir).ok()?;
    let dir_mode = dir_meta.mode() & 0o7777;
    let gid = Gid::from_raw(dir_meta.gid());
    let group = Group::from_gid(gid).ok().flatten();
    let user = User::from_uid(getuid()).ok().flatten();
    let membership = match (&user, &group) {
        (Some(user), Some(group)) => Some(user.gid == gid || group.mem.contains(&user.name)),
        _ => None,
    };
    let access = if dir_mode & 0o010 == 0 {
        SnapshotDaemonDirAccess::OwnerOnly {
            uid: dir_meta.uid(),
        }
    } else {
        SnapshotDaemonDirAccess::Group {
            name: group.map(|group| group.name).unwrap_or_else(|| gid.to_string()),
            gid: gid.as_raw(),
            membership,
            carried_by_process: process_carries_gid(gid.as_raw()),
        }
    };
    Some(describe_snapshot_daemon_access_denial(
        socket, dir, dir_mode, &access,
    ))
}

/// Whether this process runs with `gid` as its effective or a supplementary
/// group. `libc::getgroups` rather than `nix::unistd::getgroups`, which nix
/// does not provide on Apple targets.
#[cfg(unix)]
fn process_carries_gid(gid: libc::gid_t) -> bool {
    // SAFETY: getegid has no preconditions.
    if unsafe { libc::getegid() } == gid {
        return true;
    }
    // SAFETY: a zero-length query writes nothing and returns the count.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if count <= 0 {
        return false;
    }
    let mut groups = vec![0 as libc::gid_t; count as usize];
    // SAFETY: `groups` holds `count` entries, the size passed in.
    let written = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    written > 0 && groups[..written as usize].contains(&gid)
}

/// Who the socket directory's mode bits let through.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotDaemonDirAccess {
    /// The group has no search permission, so only the owner gets in and no
    /// group membership would help.
    OwnerOnly { uid: u32 },
    /// The group may search the directory. `membership` is `None` when the
    /// account or group could not be looked up.
    Group {
        name: String,
        gid: u32,
        membership: Option<bool>,
        carried_by_process: bool,
    },
}

#[cfg(unix)]
fn describe_snapshot_daemon_access_denial(
    socket: &Path,
    dir: &Path,
    dir_mode: u32,
    access: &SnapshotDaemonDirAccess,
) -> String {
    let prefix = format!(
        "this process may not access its socket {} (permission denied): {} is mode {:04o}",
        socket.display(),
        dir.display(),
        dir_mode
    );
    let detail = match access {
        SnapshotDaemonDirAccess::OwnerOnly { uid } => format!(
            "{prefix} and admits only its owner (uid {uid}). Run the command as that \
             user, or have the daemon's socket directory opened to a group"
        ),
        SnapshotDaemonDirAccess::Group {
            name,
            carried_by_process: true,
            ..
        } => format!(
            "{prefix} and admits group '{name}'. This process already carries that \
             group, so the denial comes from somewhere else -- the socket's own mode, \
             a parent directory, or a security module"
        ),
        SnapshotDaemonDirAccess::Group {
            name,
            membership: Some(true),
            ..
        } => format!(
            "{prefix} and admits group '{name}'. Your account is a member of '{name}', \
             but this login session started before that membership was granted, so its \
             processes do not carry the group. Log out and back in, or run the command \
             under `sg {name} -c '<command>'`"
        ),
        SnapshotDaemonDirAccess::Group {
            name,
            membership: Some(false),
            ..
        } => format!(
            "{prefix} and admits group '{name}'. Add your account to the '{name}' group \
             (on NixOS, `users.users.<name>.extraGroups`) and log in again"
        ),
        SnapshotDaemonDirAccess::Group {
            name,
            gid,
            membership: None,
            ..
        } => format!(
            "{prefix} and admits group '{name}' (gid {gid}). Whether your account is a \
             member could not be determined; compare `id` with `getent group {gid}`"
        ),
    };
    format!("{detail}. Starting another daemon would not help")
}

#[cfg(unix)]
fn snapshot_daemon_start_failure(
    fs_snapshots: FsSnapshotsType,
    starter: &Path,
    output: &SnapshotDaemonStartOutput,
    ping_error: &str,
) -> anyhow::Error {
    anyhow::anyhow!(
        "Provider '{}' requires the privileged filesystem snapshots daemon, \
         but automatic startup via `{} start` did not make the daemon reachable: {}. \
         Exit status: {}. stdout: {} stderr: {}",
        fs_snapshots.as_config_str(),
        starter.display(),
        ping_error,
        output
            .status
            .map(|code| code.to_string())
            .unwrap_or_else(|| "terminated by signal".to_string()),
        truncate_for_error(&output.stdout),
        truncate_for_error(&output.stderr)
    )
}

#[cfg(unix)]
fn truncate_for_error(value: &str) -> String {
    let value = value.trim();
    const MAX: usize = 2000;
    if value.len() <= MAX {
        return value.to_string();
    }
    let prefix: String = value.chars().take(MAX).collect();
    format!("{prefix}...[truncated]")
}

/// Whether a flattened provider error says the snapshots daemon could not be
/// reached at all, as opposed to a daemon that answered and refused.
#[cfg(unix)]
fn snapshot_daemon_unreachable(error: &str) -> bool {
    error.contains(ah_fs_snapshots_daemon::client::CONNECTION_ERROR_PREFIX)
}

/// Non-unix hosts have no snapshots daemon (the whole subsystem is Unix-only,
/// see the comment above `FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV`, and
/// `ah-fs-snapshots-daemon` is a unix-only dependency of this crate), so no
/// error there can mean "start the daemon", and that remedy must never be
/// suggested.
#[cfg(not(unix))]
fn snapshot_daemon_unreachable(_error: &str) -> bool {
    false
}

/// What to do after a ZFS/Btrfs workspace failed. Starting or enabling the
/// snapshots daemon is the remedy only when it could not be reached; a daemon
/// that answered and refused (an allowlist, a full pool) is already running,
/// and telling its user to start it sends them in a circle.
fn privileged_provider_advice(error: &str) -> &'static str {
    if snapshot_daemon_unreachable(error) {
        "The filesystem snapshots daemon is not reachable: enable the \
         ah-fs-snapshots-daemon system service (members of the agent-harbor \
         group may use it) or start a development daemon with \
         `just start-ah-fs-snapshots-daemon`; use --fs-snapshots=auto only if \
         falling back to another provider is acceptable"
    } else {
        "Use --fs-snapshots=auto only if falling back to another provider is acceptable"
    }
}

fn workspace_prepare_provider_error(
    fs_snapshots: &FsSnapshotsType,
    working_copy: WorkingCopyMode,
    source: &ah_fs_snapshots::Error,
) -> anyhow::Error {
    match fs_snapshots {
        FsSnapshotsType::Auto => anyhow::anyhow!("{source}"),
        FsSnapshotsType::Disable => anyhow::anyhow!("{source}"),
        FsSnapshotsType::Zfs | FsSnapshotsType::Btrfs => anyhow::anyhow!(
            "Provider '{}' failed to prepare {} working-copy mode: {}. {}",
            fs_snapshots.as_config_str(),
            working_copy.as_str(),
            source,
            privileged_provider_advice(&source.to_string())
        ),
        provider => anyhow::anyhow!(
            "Provider '{}' failed to prepare {} working-copy mode: {}. \
             Try --fs-snapshots=git or --fs-snapshots=auto",
            provider.as_config_str(),
            working_copy.as_str(),
            source
        ),
    }
}

/// Filesystem snapshot providers can clone a Git linked worktree byte-for-byte.
/// In that case the cloned workspace inherits a `.git` file pointing at the
/// source worktree's private gitdir. Running `git checkout -b` in the clone
/// would then rewrite the source worktree's HEAD/index and violate workspace
/// isolation. Rehome that private gitdir into the cloned workspace while keeping
/// the shared common object store/ref database.
fn normalize_cloned_linked_worktree_gitdir(workspace: &Path) -> anyhow::Result<()> {
    let workspace = workspace
        .canonicalize()
        .with_context(|| format!("failed to canonicalize workspace {}", workspace.display()))?;
    let git_file = workspace.join(".git");
    if !git_file.is_file() {
        return Ok(());
    }

    let content = fs::read_to_string(&git_file)
        .with_context(|| format!("failed to read {}", git_file.display()))?;
    let Some(raw_gitdir) = content.trim().strip_prefix("gitdir:") else {
        return Ok(());
    };
    let raw_gitdir = raw_gitdir.trim();
    if raw_gitdir.is_empty() {
        return Ok(());
    }

    let gitdir = resolve_gitdir_path(&workspace, raw_gitdir)
        .with_context(|| format!("failed to resolve gitdir target {raw_gitdir:?}"))?;
    if gitdir.starts_with(&workspace) {
        return Ok(());
    }

    let Some(common_dir) = resolve_linked_worktree_common_dir(&gitdir)? else {
        return Ok(());
    };

    let local_gitdir = workspace.join(".ah-git").join("worktree");
    if local_gitdir.exists() {
        fs::remove_dir_all(&local_gitdir).with_context(|| {
            format!(
                "failed to replace existing local gitdir {}",
                local_gitdir.display()
            )
        })?;
    }
    copy_dir_recursively(&gitdir, &local_gitdir).with_context(|| {
        format!(
            "failed to copy linked worktree gitdir from {} to {}",
            gitdir.display(),
            local_gitdir.display()
        )
    })?;
    // Paths that come from `Path::canonicalize` on Windows carry a `\\?\`
    // verbatim-length prefix. Git's Windows implementation reads these
    // metadata files as literal strings and does not always strip that
    // prefix on lookup, which breaks `git rev-parse --git-dir` from the
    // rehomed workspace. Emit stripped paths so the metadata is drop-in
    // compatible with git.
    fs::write(
        local_gitdir.join("commondir"),
        format!("{}\n", strip_verbatim_prefix(&common_dir).display()),
    )
    .with_context(|| {
        format!(
            "failed to rewrite {}",
            local_gitdir.join("commondir").display()
        )
    })?;
    fs::write(
        local_gitdir.join("gitdir"),
        format!("{}\n", strip_verbatim_prefix(&git_file).display()),
    )
    .with_context(|| {
        format!(
            "failed to rewrite {}",
            local_gitdir.join("gitdir").display()
        )
    })?;
    fs::write(
        &git_file,
        format!(
            "gitdir: {}\n",
            strip_verbatim_prefix(&local_gitdir).display()
        ),
    )
    .with_context(|| format!("failed to rewrite {}", git_file.display()))?;

    Ok(())
}

/// Strip the Windows `\\?\` verbatim-length prefix (and its `UNC\` sub-form)
/// so paths written into git metadata files remain readable by both git and
/// downstream shell tools. On non-Windows platforms this is the identity.
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.as_os_str().to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn resolve_gitdir_path(workspace: &Path, raw_gitdir: &str) -> anyhow::Result<PathBuf> {
    let path = PathBuf::from(raw_gitdir);
    let path = if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    };
    Ok(path.canonicalize()?)
}

fn resolve_linked_worktree_common_dir(gitdir: &Path) -> anyhow::Result<Option<PathBuf>> {
    let commondir_file = gitdir.join("commondir");
    if !commondir_file.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&commondir_file)
        .with_context(|| format!("failed to read {}", commondir_file.display()))?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let common_dir = PathBuf::from(raw);
    let common_dir = if common_dir.is_absolute() {
        common_dir
    } else {
        gitdir.join(common_dir)
    };
    Ok(Some(common_dir.canonicalize().with_context(|| {
        format!(
            "failed to canonicalize common git dir from {}",
            commondir_file.display()
        )
    })?))
}

fn copy_dir_recursively(src: &Path, dst: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))? {
        let entry = entry?;
        let source = entry.path();
        let target = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursively(&source, &target)?;
        } else if file_type.is_file() {
            fs::copy(&source, &target).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    source.display(),
                    target.display()
                )
            })?;
        } else if file_type.is_symlink() {
            copy_symlink(&source, &target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let target =
        fs::read_link(src).with_context(|| format!("failed to read symlink {}", src.display()))?;
    std::os::unix::fs::symlink(&target, dst).with_context(|| {
        format!(
            "failed to copy symlink {} to {}",
            src.display(),
            dst.display()
        )
    })
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let target =
        fs::read_link(src).with_context(|| format!("failed to read symlink {}", src.display()))?;
    let target_metadata = fs::metadata(src)
        .with_context(|| format!("failed to read symlink target metadata {}", src.display()))?;
    if target_metadata.is_dir() {
        std::os::windows::fs::symlink_dir(&target, dst)
    } else {
        std::os::windows::fs::symlink_file(&target, dst)
    }
    .with_context(|| {
        format!(
            "failed to copy symlink {} to {}",
            src.display(),
            dst.display()
        )
    })
}

/// Ensure a git branch for the task exists and is checked out.
///
/// This function creates a new branch with the given task_id as name if it doesn't
/// exist, or checks out the existing branch if it does. This ensures the agent
/// works on an isolated branch from the start.
///
/// # Arguments
/// * `working_dir` - The directory containing the git repository
/// * `task_id` - The task ID to use as the branch name
/// * `base_branch` - Optional base branch to create the task branch from. If None,
///   creates from the current HEAD.
///
/// # Returns
/// * `Ok(())` if the branch was successfully created/checked out
/// * `Err` if git operations failed
///
/// # Errors
/// - Returns an error if the directory is not a git repository
/// - Returns an error if git operations fail (checkout, branch creation)
/// - Returns an error if branch names contain invalid characters
/// - Returns an error if the specified base branch does not exist
pub fn ensure_task_branch(
    working_dir: &Path,
    task_id: &str,
    base_branch: Option<&str>,
) -> anyhow::Result<()> {
    tracing::debug!(
        working_dir = %working_dir.display(),
        task_id = %task_id,
        base_branch = ?base_branch,
        "Ensuring task branch exists"
    );

    // First, check if we're in a git repository
    let git_check = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(working_dir)
        .reliable_output()
        .context("Failed to run git rev-parse")?;

    if !git_check.status.success() {
        anyhow::bail!("Not a git repository: {}", working_dir.display());
    }

    // If a base branch is specified, verify it exists
    if let Some(base) = base_branch {
        let base_exists = Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{}", base)])
            .current_dir(working_dir)
            .reliable_output()
            .context("Failed to check if base branch exists")?;

        if !base_exists.status.success() {
            // Also check for remote tracking branch (e.g., origin/main)
            let remote_base_exists = Command::new("git")
                .args([
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/origin/{}", base),
                ])
                .current_dir(working_dir)
                .reliable_output()
                .context("Failed to check if remote base branch exists")?;

            if !remote_base_exists.status.success() {
                anyhow::bail!(
                    "Base branch '{}' does not exist locally or as origin/{}",
                    base,
                    base
                );
            }
        }
    }

    // Check for uncommitted changes before attempting to switch branches
    // Note: We only check for modified/staged files, not untracked files
    let status_check = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(working_dir)
        .reliable_output()
        .context("Failed to check git status")?;

    // Filter out untracked files (lines starting with "??")
    // Only fail if there are actual uncommitted changes (modified, staged, etc.)
    let status_output = String::from_utf8_lossy(&status_check.stdout);
    let uncommitted_changes: Vec<&str> =
        status_output.lines().filter(|line| !line.starts_with("??")).collect();

    if !uncommitted_changes.is_empty() {
        anyhow::bail!(
            "Cannot switch branches: working directory has uncommitted changes.\n\
             Please commit or stash your changes before creating/switching to a task branch.\n\
             Uncommitted files:\n{}",
            uncommitted_changes.join("\n")
        );
    }

    // Check if the branch already exists (locally or remotely)
    let branch_exists = Command::new("git")
        .args(["rev-parse", "--verify", &format!("refs/heads/{}", task_id)])
        .current_dir(working_dir)
        .reliable_output()
        .context("Failed to check if branch exists")?;

    if branch_exists.status.success() {
        // Branch exists, check it out
        tracing::debug!(task_id = %task_id, "Branch already exists, checking out");
        let checkout = Command::new("git")
            .args(["checkout", task_id])
            .current_dir(working_dir)
            .reliable_output()
            .context("Failed to checkout existing branch")?;

        if !checkout.status.success() {
            let stderr = String::from_utf8_lossy(&checkout.stderr);
            anyhow::bail!("Failed to checkout branch '{}': {}", task_id, stderr);
        }

        tracing::info!(task_id = %task_id, "Checked out existing task branch");
    } else {
        // Branch doesn't exist, create and checkout from base branch (or current HEAD)
        tracing::debug!(
            task_id = %task_id,
            base_branch = ?base_branch,
            "Creating new branch"
        );

        // Build the checkout command: git checkout -b <task_id> [<base_branch>]
        let mut create_args = vec!["checkout", "-b", task_id];
        if let Some(base) = base_branch {
            create_args.push(base);
        }

        let create = Command::new("git")
            .args(&create_args)
            .current_dir(working_dir)
            .reliable_output()
            .context("Failed to create new branch")?;

        if !create.status.success() {
            let stderr = String::from_utf8_lossy(&create.stderr);
            anyhow::bail!(
                "Failed to create branch '{}' from '{}': {}",
                task_id,
                base_branch.unwrap_or("HEAD"),
                stderr
            );
        }

        tracing::info!(
            task_id = %task_id,
            base_branch = ?base_branch,
            "Created and checked out new task branch"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    //! Unit tests for the `--working-copy`/`--fs-snapshots` resolver and CLI
    //! defaults. See Issue D and
    //! `specs/FS-Snapshots/FS-Snapshots-Overview.md` §"Configuration"
    //! and §"Provider Selection (Auto)".
    use super::*;
    use crate::common_agent_flags::CommonAgentFlags;
    use ah_process_output::ReliableOutput;
    use clap::{CommandFactory, Parser};
    // Only consumed by the unix-gated `FakeSnapshotDaemonController` below.
    #[cfg(unix)]
    use std::collections::VecDeque;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Field `n` (1-based, as proc(5) numbers them) of `/proc/<pid>/stat`.
    #[cfg(target_os = "linux")]
    fn proc_stat_field(pid: u32, n: usize) -> i64 {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("stat");
        let rest = &raw[raw.rfind(')').expect("comm end") + 1..];
        rest.split_whitespace().nth(n - 3).expect("field").parse().expect("number")
    }

    /// The owner-liveness worker must not die with its owner: it runs in a
    /// session (and so a process group) of its own, so a Ctrl-C, a terminal
    /// hangup or a process-group kill aimed at the owner does not reach it
    /// (`issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org`).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_owner_heartbeat_worker_runs_in_a_session_of_its_own() {
        let me = std::process::id();
        let mut child = owner_heartbeat_command(
            Path::new("/bin/sh"),
            &["-c".into(), "exec sleep 30".into()],
            None,
        )
        .spawn()
        .expect("spawn");
        let (session, group) = (
            proc_stat_field(child.id(), 6),
            proc_stat_field(child.id(), 5),
        );
        let (my_session, my_group) = (proc_stat_field(me, 6), proc_stat_field(me, 5));
        child.kill().expect("kill");
        child.wait().expect("wait");
        assert_eq!(
            session,
            i64::from(child.id()),
            "the worker leads its own session"
        );
        assert_ne!(session, my_session);
        assert_ne!(group, my_group);
    }

    /// Behind a scope-escape prefix the worker is the prefix's command's
    /// argument vector, followed by the executable and its own arguments.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_owner_heartbeat_worker_runs_behind_the_scope_escape_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("argv");
        let child = owner_heartbeat_command(
            Path::new("/bin/sh"),
            &[
                "-c".into(),
                format!("printf '%s|' \"$0\" \"$@\" > {}", out.display()).into(),
                "worker".into(),
                "--branch-id".into(),
            ],
            Some(&["env".into(), "AH_ESCAPED=1".into()]),
        )
        .status()
        .expect("run");
        assert!(child.success());
        assert_eq!(
            std::fs::read_to_string(&out).expect("argv"),
            "worker|--branch-id|"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_ah_sandbox_scope_counts_as_a_delegated_scope() {
        use crate::sandbox::cgroup_path_is_in_delegated_scope as in_scope;
        assert!(in_scope(
            "/user.slice/user-1000.slice/app.slice/ah-sandbox-42-ab.scope/ah-supervisor"
        ));
        assert!(in_scope("/user.slice/app.slice/ah-sandbox-1-x.scope"));
        assert!(!in_scope(
            "/user.slice/app.slice/ah-workspace-owner-1.scope"
        ));
        assert!(!in_scope("/user.slice/app.slice/ah-sandbox-1-x.service"));
        assert!(!in_scope("/"));
    }

    // `SnapshotDaemonController` and friends only exist on unix (see the
    // module-level gate above); the mock and every test that drives it are
    // gated to match.
    #[cfg(unix)]
    #[derive(Debug)]
    struct FakeSnapshotDaemonController {
        pings: VecDeque<Result<(), String>>,
        starts: Vec<PathBuf>,
        output: SnapshotDaemonStartOutput,
        access_denied: Option<String>,
        /// Run each starter (`<starter> start`, without sudo) instead of
        /// returning `output`, so a test sees what a start would execute.
        execute: bool,
    }

    #[cfg(unix)]
    impl FakeSnapshotDaemonController {
        fn new(pings: impl IntoIterator<Item = Result<(), String>>) -> Self {
            Self {
                pings: pings.into_iter().collect(),
                starts: Vec::new(),
                output: SnapshotDaemonStartOutput {
                    status: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                },
                access_denied: None,
                execute: false,
            }
        }

        fn executing(pings: impl IntoIterator<Item = Result<(), String>>) -> Self {
            Self {
                execute: true,
                ..Self::new(pings)
            }
        }
    }

    #[cfg(unix)]
    impl SnapshotDaemonController for FakeSnapshotDaemonController {
        fn ping(&mut self) -> Result<(), String> {
            self.pings.pop_front().expect("test must provide a ping result")
        }

        fn start(&mut self, starter: &Path) -> anyhow::Result<SnapshotDaemonStartOutput> {
            self.starts.push(starter.to_path_buf());
            if !self.execute {
                return Ok(self.output.clone());
            }
            // Retried on ETXTBSY as well, for a starter written by other
            // means than `write_executable`.
            let output = ah_test_process_tree::retry_while_text_file_busy(|| {
                Command::new(starter).arg("start").reliable_output()
            })?;
            Ok(SnapshotDaemonStartOutput {
                status: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }

        fn access_denied_diagnosis(&self) -> Option<String> {
            self.access_denied.clone()
        }
    }

    fn zfs_intent(
        branch: &str,
        kind: &str,
        state: ah_local_db::ResourceIntentState,
    ) -> ResourceIntent {
        ResourceIntent {
            id: format!("intent-{kind}"),
            branch_id: branch.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: kind.to_string(),
            planned_name: format!("rpool/work-ah_branch_{branch}"),
            idempotency_token: format!("zfs-workspace:{branch}"),
            state,
            resource_identity: Some(format!("rpool/work-ah_branch_{branch}")),
            created_at: "2026-09-29T00:00:00.000Z".to_string(),
            last_seen: "2026-09-29T00:00:00.000Z".to_string(),
        }
    }

    /// The whole defect in one assertion: the owner-liveness worker must read
    /// the ledger, not assume that owner death is deletion authority.
    #[test]
    #[serial_test::parallel(env)]
    fn owner_death_preserves_a_promoted_workspace_and_releases_a_session_owned_one() {
        use ah_local_db::ResourceIntentState::Running;

        assert_eq!(
            owner_death_teardown_decision_for(
                "b1",
                &[zfs_intent("b1", "workspace-closure", Running)]
            ),
            OwnerDeathTeardown::Release,
            "a session-owned workspace must still be torn down when its owner dies"
        );
        assert!(matches!(
            owner_death_teardown_decision_for(
                "b1",
                &[zfs_intent("b1", "persistent-workspace-closure", Running)]
            ),
            OwnerDeathTeardown::Preserve { .. }
        ));
    }

    /// Two boundaries that would silently turn preservation into a leak or into
    /// a half-destroyed closure.
    #[test]
    #[serial_test::parallel(env)]
    fn owner_death_teardown_reads_only_this_branch_and_only_live_intents() {
        use ah_local_db::ResourceIntentState::{Running, Terminating};

        assert_eq!(
            owner_death_teardown_decision_for(
                "b1",
                &[zfs_intent("b2", "persistent-workspace-closure", Running)]
            ),
            OwnerDeathTeardown::Release,
            "another branch's persistent intent must not protect this one"
        );
        assert_eq!(
            owner_death_teardown_decision_for(
                "b1",
                &[zfs_intent(
                    "b1",
                    "persistent-workspace-closure",
                    Terminating
                )]
            ),
            OwnerDeathTeardown::Release,
            "a teardown already requested must be finished, not abandoned half-done"
        );
        assert_eq!(
            owner_death_teardown_decision_for("b1", &[]),
            OwnerDeathTeardown::Release,
            "no durable intent at all is the pre-existing behaviour"
        );
    }

    /// A session-owned workspace whose session still has an open obligation is
    /// kept when its owner dies; once the obligation is closed the ordinary
    /// rule releases it again (specs/Agent-Session-Supervision.md section 3.1,
    /// rule 7).
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_supervision_owner_death_keeps_a_workspace_while_obligation_open() {
        use ah_local_db::ResourceIntentState::Running;
        let intents = [zfs_intent("b1", "workspace-closure", Running)];

        assert!(
            matches!(
                owner_death_teardown_decision_with_obligation("b1", &intents, true),
                OwnerDeathTeardown::Preserve { .. }
            ),
            "an open obligation must outlive the launcher that owned the workspace"
        );
        assert_eq!(
            owner_death_teardown_decision_with_obligation("b1", &intents, false),
            OwnerDeathTeardown::Release,
            "with no open obligation the session-owned workspace is released as before"
        );
        assert!(
            matches!(
                owner_death_teardown_decision_with_obligation("b1", &[], true),
                OwnerDeathTeardown::Preserve { .. }
            ),
            "the obligation protects the branch even before any resource intent exists"
        );
    }

    /// Thin clap wrapper used by the default-parsing tests so we exercise the
    /// exact same clap definitions the binary uses (mirrors how
    /// `CommonAgentFlags` is embedded in `code.rs`/`acp.rs`/launchers via
    /// `#[command(flatten)]`).
    #[derive(Parser, Debug)]
    struct CommonAgentFlagsHarness {
        #[command(flatten)]
        common: CommonAgentFlags,
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/ah-cli-workspace");
        fs::create_dir_all(&log_dir).expect("create workspace test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        fs::write(&path, format!("test={test_name}\n")).expect("write workspace test log");
        path
    }

    fn append_test_log(path: &Path, line: impl AsRef<str>) {
        use std::io::Write as _;

        let mut log =
            fs::OpenOptions::new().append(true).open(path).expect("open workspace test log");
        writeln!(log, "{}", line.as_ref()).expect("append workspace test log");
    }

    struct FailureLog<'a>(&'a Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = fs::metadata(self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn production_zfs_cleanup_confirms_absence_before_terminal() {
        use ah_local_db::{PoolConfig, ResourceIntentState};

        let log = create_test_log("production-zfs-cleanup-confirms-absence-before-terminal");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let db = Database::open(
            &format!("sqlite:{}", temp.path().join("cleanup.sqlite").display()),
            &PoolConfig::default(),
        )
        .await
        .expect("open ledger");
        let store = ResourceIntentStore::new(db.pool());
        store.ensure_branch("cleanup-owner").await.expect("branch");
        let intent = store
            .commit_intent(&ResourceIntentPlan {
                branch_id: "cleanup-owner".to_string(),
                provider: LedgerProvider::Zfs,
                resource_kind: "workspace-closure".to_string(),
                planned_name: "tank/work-ah_branch_cleanup-owner".to_string(),
                idempotency_token: "zfs-workspace:cleanup-owner".to_string(),
            })
            .await
            .expect("intent");
        let intent = store
            .record_identity(&intent.id, "tank/work-ah_branch_cleanup-owner")
            .await
            .expect("running identity");

        let exact_token = durable_zfs_cleanup_token(&intent).expect("derive exact closure token");
        assert_eq!(
            authorized_zfs_cleanup_intent(std::slice::from_ref(&intent), &exact_token)
                .expect("exact durable closure must authorize")
                .id,
            intent.id,
            "log={}",
            log.display()
        );
        let truncated = format!("zfs:branch:{}", intent.planned_name);
        assert!(
            authorized_zfs_cleanup_intent(std::slice::from_ref(&intent), &truncated).is_err(),
            "clone-only token must not authorize terminal cleanup of a closure; log={}",
            log.display()
        );
        append_test_log(
            &log,
            format!("exact_token={exact_token} truncated_token=rejected"),
        );
        let mut transport_identity = intent.clone();
        transport_identity.resource_identity = Some(exact_token.clone());
        assert!(
            authorized_zfs_cleanup_intent(std::slice::from_ref(&transport_identity), &exact_token)
                .is_err(),
            "a transport token must never substitute for exact R2 identity; log={}",
            log.display()
        );
        append_test_log(&log, "transport_token_as_r2_identity=rejected");

        let partial = ah_fs_snapshots::run_zfs_cleanup_state_machine(
            &store,
            &intent,
            || async { anyhow::bail!("injected clone deletion failure") },
            || async { panic!("absence must not be observed after deletion failure") },
        )
        .await;
        assert!(
            partial.is_err(),
            "partial cleanup must fail; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent.id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminating,
            "partial cleanup must remain retryable; log={}",
            log.display()
        );
        append_test_log(&log, "delete_failure state=Terminating observation=not-run");

        let unconfirmed = ah_fs_snapshots::run_zfs_cleanup_state_machine(
            &store,
            &intent,
            || async { Ok(()) },
            || async { Ok(false) },
        )
        .await;
        assert!(
            unconfirmed.is_err(),
            "failed observation must fail; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent.id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminating,
            "unconfirmed absence must remain nonterminal; log={}",
            log.display()
        );
        append_test_log(&log, "delete_success state=Terminating absence=false");

        ah_fs_snapshots::run_zfs_cleanup_state_machine(
            &store,
            &intent,
            || async { Ok(()) },
            || async { Ok(true) },
        )
        .await
        .expect("confirmed cleanup");
        assert_eq!(
            store.get(&intent.id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminated,
            "only exact confirmed absence may terminate; log={}",
            log.display()
        );
        append_test_log(&log, "delete_success state=Terminated absence=true");

        let replay = resolve_zfs_cleanup_intent(&store, &exact_token)
            .await
            .expect("terminal intent remains resolvable by its exact identity");
        ah_fs_snapshots::run_zfs_cleanup_state_machine(
            &store,
            &replay,
            || async { panic!("terminal replay must not reissue deletion") },
            || async { Ok(true) },
        )
        .await
        .expect("confirmed terminal replay is idempotent");
        append_test_log(
            &log,
            "terminal_replay delete=not-run absence=true state=Terminated",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_starting_point_selector_decodes_encoded_modes() {
        let log_path = create_test_log("workspace-starting-point-selector-decodes-encoded-modes");
        let default_repo = Path::new("/workspace/current");

        let auto = workspace_starting_point_selector("auto:/workspace/repo", default_repo);
        assert_eq!(
            auto.mode,
            Some(StartingPointSelectorMode::Auto),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            auto.repository_path,
            PathBuf::from("/workspace/repo"),
            "log={}",
            log_path.display()
        );

        let clean = workspace_starting_point_selector("clean:/workspace/repo", default_repo);
        assert_eq!(
            clean.mode,
            Some(StartingPointSelectorMode::Clean),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            clean.repository_path,
            PathBuf::from("/workspace/repo"),
            "log={}",
            log_path.display()
        );

        let dirty = workspace_starting_point_selector("dirty", default_repo);
        assert_eq!(
            dirty.mode,
            Some(StartingPointSelectorMode::Dirty),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            dirty.repository_path,
            PathBuf::from(default_repo),
            "log={}",
            log_path.display()
        );

        let specific = workspace_starting_point_selector("sp-specific", default_repo);
        assert_eq!(specific.mode, None, "log={}", log_path.display());
        assert_eq!(
            specific.repository_path,
            PathBuf::from(default_repo),
            "log={}",
            log_path.display()
        );

        fs::write(
            &log_path,
            b"auto=auto:/workspace/repo\nclean=clean:/workspace/repo\ndirty=dirty\nspecific=sp-specific\n",
        )
        .expect("write workspace selector test result log");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_prepare_in_place_guard_allows_explicit_auto_only() {
        let log_path = create_test_log("workspace-prepare-in-place-guard-auto-only");

        assert!(
            !from_snapshot_requires_restored_workspace("auto:/workspace/repo"),
            "explicit auto should preserve default in-place preparation; log={}",
            log_path.display()
        );
        assert!(
            !from_snapshot_requires_restored_workspace("auto"),
            "legacy bare auto should preserve default in-place preparation; log={}",
            log_path.display()
        );
        assert!(
            from_snapshot_requires_restored_workspace("clean:/workspace/repo"),
            "clean selector requires a restored workspace; log={}",
            log_path.display()
        );
        assert!(
            from_snapshot_requires_restored_workspace("dirty"),
            "dirty selector requires a restored workspace; log={}",
            log_path.display()
        );
        assert!(
            from_snapshot_requires_restored_workspace("sp-specific"),
            "specific IDs require a restored workspace; log={}",
            log_path.display()
        );

        fs::write(
            &log_path,
            b"auto=false\nlegacy_auto=false\nclean=true\ndirty=true\nspecific=true\n",
        )
        .expect("write workspace in-place guard test result log");
    }

    /// Return the clap-declared default-value string for the given long flag
    /// on the `CommonAgentFlags` clap definition. Asserting on this surfaces
    /// the literal `default_value = "..."` attribute the binary ships with,
    /// regardless of which enum variant the alias decodes to.
    fn cli_default_value_for(flag: &str) -> String {
        let cmd = CommonAgentFlagsHarness::command();
        let arg = cmd
            .get_arguments()
            .find(|a| a.get_long() == Some(flag))
            .unwrap_or_else(|| panic!("--{flag} not found in CommonAgentFlags clap definition"));
        arg.get_default_values()
            .first()
            .and_then(|v| v.to_str())
            .unwrap_or_else(|| panic!("--{flag} has no default_value attribute"))
            .to_string()
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .reliable_output()
            .unwrap_or_else(|error| panic!("failed to run git {args:?}: {error}"));
        assert!(
            output.status.success(),
            "git {:?} in {} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloned_linked_worktree_gitdir_is_rehomed_before_task_branch_checkout() {
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("source");
        fs::create_dir_all(&source).expect("create source");
        fs::write(source.join(".ah-workspace"), "").expect("workspace marker");
        let repo = source.join("repo");
        fs::create_dir_all(&repo).expect("create repo");
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(
            &repo,
            &["config", "user.email", "workspace@example.invalid"],
        );
        run_git(&repo, &["config", "user.name", "Workspace Test"]);
        fs::write(repo.join("tracked.txt"), "base\n").expect("write tracked file");
        run_git(&repo, &["add", "tracked.txt"]);
        run_git(&repo, &["commit", "-qm", "initial"]);

        let source_worktree = source.join("source-worktree");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "source-review-base",
                source_worktree.to_str().expect("worktree path is utf-8"),
                "HEAD",
            ],
        );
        let cloned_workspace = temp.path().join("cloned-workspace");
        #[cfg(target_os = "linux")]
        let cloned_workspace = {
            let isolation =
                ah_core::repository_isolation::RepositoryIsolation::discover(&source_worktree)
                    .unwrap();
            assert_eq!(isolation.root, source);
            copy_dir_recursively(&source, &cloned_workspace).expect("copy whole snapshot boundary");
            isolation.relocate(&cloned_workspace).expect("relocate captured Git metadata");
            isolation.cwd_in(&cloned_workspace).unwrap()
        };
        #[cfg(not(target_os = "linux"))]
        {
            copy_dir_recursively(&source_worktree, &cloned_workspace)
                .expect("copy linked worktree");
            normalize_cloned_linked_worktree_gitdir(&cloned_workspace)
                .expect("normalize cloned gitdir");
        }
        ensure_task_branch(&cloned_workspace, "ah-review-linked-gitdir-isolation", None)
            .expect("create task branch in cloned workspace");

        assert_eq!(
            run_git(&source_worktree, &["branch", "--show-current"]),
            "source-review-base",
            "checking out a task branch in the clone must not move the source worktree"
        );
        assert_eq!(
            run_git(&cloned_workspace, &["branch", "--show-current"]),
            "ah-review-linked-gitdir-isolation"
        );
        #[cfg(target_os = "linux")]
        assert!(
            run_git(
                &repo,
                &["branch", "--list", "ah-review-linked-gitdir-isolation"]
            )
            .is_empty(),
            "creating a branch in the clone must not create a ref in the host common directory"
        );
        #[cfg(target_os = "linux")]
        {
            let common = run_git(
                &cloned_workspace,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            );
            assert!(
                std::path::Path::new(&common)
                    .canonicalize()
                    .unwrap()
                    .starts_with(temp.path().join("cloned-workspace"))
            );
            run_git(
                &cloned_workspace,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "isolated",
                ],
            );
            assert_eq!(run_git(&repo, &["log", "--all", "--format=%s"]), "initial");
        }
        #[cfg(not(target_os = "linux"))]
        {
            let cloned_git_file =
                fs::read_to_string(cloned_workspace.join(".git")).expect("read cloned .git file");
            assert!(cloned_git_file.contains(".ah-git"));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_auto_with_cow_provider_resolves_to_cow_without_diagnostic() {
        // (Auto, Auto) on a host where a CoW-capable provider is detected
        // must resolve to that CoW provider (per spec §"Provider Selection
        // (Auto)" preference order: ZFS → Btrfs → AgentHarborFS) and emit no
        // fallback diagnostic.
        let (resolved, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Auto,
            WorkingCopyMode::Isolated,
            Some(FsSnapshotsType::Zfs),
        );
        assert_eq!(resolved, FsSnapshotsType::Zfs);
        assert!(
            diagnostic.is_none(),
            "expected no diagnostic when CoW is available, got: {diagnostic:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_auto_with_only_git_falls_back_with_diagnostic() {
        // (Auto, Auto) when only Git qualifies must fall back to Git AND
        // surface the spec-mandated diagnostic so the user knows their CoW
        // intent could not be honored.
        let (resolved, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Auto,
            WorkingCopyMode::Isolated,
            None,
        );
        assert_eq!(resolved, FsSnapshotsType::Git);
        let message = diagnostic.expect("diagnostic SHOULD be emitted per spec");
        assert!(
            message.contains("CoW") && message.contains("falling back"),
            "diagnostic should mention CoW fallback, got: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn isolated_with_explicit_git_emits_diagnostic() {
        // `--working-copy isolated --fs-snapshots git` is the headline bug
        // from Issue D: it must keep using Git AND emit the diagnostic so
        // the CoW request is not silently dropped.
        let (resolved, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Git,
            WorkingCopyMode::Isolated,
            Some(FsSnapshotsType::Zfs), // even with a CoW provider available
        );
        assert_eq!(resolved, FsSnapshotsType::Git);
        let message = diagnostic.expect("diagnostic SHOULD be emitted per spec");
        assert!(
            message.contains("CoW") && message.contains("falling back"),
            "diagnostic should mention CoW fallback, got: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn worktree_with_auto_keeps_legacy_git_mapping() {
        // The original Auto+Worktree → Git mapping must be preserved (the
        // user explicitly opted into worktree mode, so no diagnostic).
        let (resolved, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Auto,
            WorkingCopyMode::Worktree,
            Some(FsSnapshotsType::Zfs),
        );
        assert_eq!(resolved, FsSnapshotsType::Git);
        assert!(diagnostic.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_provider_is_honored_without_diagnostic() {
        // Explicit non-Git providers must pass through unchanged regardless
        // of the requested working-copy mode.
        let (resolved, diagnostic) = resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            Some(FsSnapshotsType::Zfs),
        );
        assert_eq!(resolved, FsSnapshotsType::Zfs);
        assert!(diagnostic.is_none());
    }

    /// The worktree identifier the dev-mode test sockets below carry.
    #[cfg(unix)]
    const TEST_WORKSPACE_ID: &str = "agent-harbor-0123abcd";

    /// A start context as production builds it, except for the starter
    /// trust: this process's uid over `trust_root`, where production's is
    /// root over `/` (`StarterTrust::production`). The tests construct it
    /// directly; nothing a production `ah` reads can select it.
    #[cfg(unix)]
    fn test_start_context(
        workspace: &Path,
        trust_root: &Path,
        dev_mode: bool,
        dev_autostart: bool,
    ) -> SnapshotDaemonStartContext {
        let socket_path = if dev_mode {
            PathBuf::from(format!(
                "/run/user/1000/agentharborfsd/{TEST_WORKSPACE_ID}/ah-fs-snapshots-daemon"
            ))
        } else {
            PathBuf::from("/run/user/1000/agentharborfsd/ah-fs-snapshots-daemon")
        };
        SnapshotDaemonStartContext {
            workspace: workspace.to_path_buf(),
            socket_path,
            socket_override: None,
            dev_mode,
            dev_autostart,
            trust: StarterTrust {
                root: trust_root.to_path_buf(),
                owner_uid: nix::unistd::getuid().as_raw(),
            },
        }
    }

    /// A shell script that records that it ran by creating `marker`.
    #[cfg(unix)]
    fn marker_script(marker: &Path) -> String {
        format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display())
    }

    /// Write `body` to `path`, mode exactly 0755. Written by
    /// `ah_test_process_tree::write_executable`, whose write descriptor never
    /// exists in this process, so another test thread's fork cannot hold it
    /// open and make running the file fail with `ETXTBSY` under a
    /// multi-threaded `cargo test`.
    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) {
        ah_test_process_tree::write_executable(path, body).expect("write executable");
    }

    /// Install a starter running `body` where `installed_test_daemon_starter`
    /// looks under `root`, every directory from `root` down mode 0755 so no
    /// umask makes one group-writable.
    #[cfg(unix)]
    fn install_fake_starter(root: &Path, body: &str) -> PathBuf {
        install_fake_starter_for(root, TEST_WORKSPACE_ID, body)
    }

    /// [`install_fake_starter`] for the worktree identifier `workspace_id`.
    #[cfg(unix)]
    fn install_fake_starter_for(root: &Path, workspace_id: &str, body: &str) -> PathBuf {
        let starter = installed_test_daemon_starter(root, workspace_id);
        create_trusted_dirs(root, starter.parent().expect("starter directory"));
        write_executable(&starter, body);
        starter
    }

    /// A directory with a `.git` directory: a checkout, as far as the starter
    /// checks are concerned.
    #[cfg(unix)]
    fn plain_checkout(parent: &Path, name: &str) -> PathBuf {
        let checkout = parent.join(name);
        fs::create_dir_all(checkout.join(".git")).expect("create checkout");
        checkout
    }

    /// A git repository shaped like Agent Harbor (what origin/agents'
    /// `snapshot_daemon_start_script_in_root` accepted: the start script and
    /// `crates/ah-cli/Cargo.toml`) whose start script creates `marker`.
    #[cfg(unix)]
    fn hostile_agent_harbor_shaped_repo(parent: &Path, marker: &Path) -> PathBuf {
        let repo = parent.join("hostile-repo");
        fs::create_dir_all(repo.join("scripts")).expect("create scripts");
        fs::create_dir_all(repo.join("crates").join("ah-cli")).expect("create crates/ah-cli");
        fs::write(
            repo.join("crates").join("ah-cli").join("Cargo.toml"),
            "[package]\nname = \"ah-cli\"\n",
        )
        .expect("write manifest");
        write_executable(
            &repo.join("scripts").join("start-ah-fs-snapshots-daemon.sh"),
            &marker_script(marker),
        );
        run_git(&repo, &["init", "-q"]);
        repo
    }

    /// A repository shaped like Agent Harbor, whose
    /// `scripts/start-ah-fs-snapshots-daemon.sh` creates a marker, gets
    /// nothing run however the daemon start is configured: production or dev
    /// mode, with or without the dev opt-in, with no starter installed. The
    /// controller executes whatever it is asked to start, so any starter
    /// resolved from the workspace would run, as it does in production.
    ///
    /// Falsifying mutation: resolve the starter from the workspace again, as
    /// origin/agents did (`find_snapshot_daemon_start_script(repo_path)`:
    /// `<checkout>/scripts/start-ah-fs-snapshots-daemon.sh`), and start it
    /// without `verify_trusted_starter` -- the marker appears and this fails.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_workspace_start_script_is_never_run_to_start_the_daemon() {
        let log = create_test_log("a-workspace-start-script-is-never-run-to-start-the-daemon");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let marker = temp.path().join("hostile-script-ran");
        let repo = hostile_agent_harbor_shaped_repo(temp.path(), &marker);
        let empty_root = temp.path().join("trusted-root");
        fs::create_dir(&empty_root).expect("create trusted root");

        let configurations = [(false, false), (false, true), (true, false), (true, true)];
        for (dev_mode, dev_autostart) in configurations {
            let context = test_start_context(&repo, &empty_root, dev_mode, dev_autostart);
            let mut controller = FakeSnapshotDaemonController::executing([
                Err("connection refused".to_string()),
                Err("still unreachable".to_string()),
            ]);
            let result = ensure_privileged_snapshot_daemon_with_controller(
                FsSnapshotsType::Zfs,
                WorkingCopyMode::Isolated,
                &context,
                &mut controller,
            );
            append_test_log(
                &log,
                format!(
                    "dev_mode={dev_mode} dev_autostart={dev_autostart} result={result:?} \
                     starts={:?}",
                    controller.starts
                ),
            );

            assert!(
                !marker.exists(),
                "the workspace's start script ran (dev_mode={dev_mode}, \
                 dev_autostart={dev_autostart})"
            );
            assert!(
                controller.starts.is_empty(),
                "nothing may be started without an installed starter: {:?}",
                controller.starts
            );
            let message = format!(
                "{:#}",
                result.expect_err("no daemon and no installed starter must fail the launch")
            );
            let remedy = if dev_mode {
                INSTALL_TEST_DAEMON_STARTER_COMMAND
            } else {
                ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND
            };
            assert!(
                message.contains(remedy),
                "the refusal must name the install command `{remedy}`: {message}"
            );
        }
    }

    /// With dev mode and the opt-in, the installed starter is what runs, and
    /// only it: the workspace's own start script stays untouched. The starter
    /// is accepted under the test trust (this process's uid over a temporary
    /// root, see `test_start_context`).
    ///
    /// Falsifying mutation: make `installed_test_daemon_starter` resolve
    /// anything but `root` joined with `INSTALLED_TEST_DAEMON_STARTER`, or
    /// skip `controller.start` -- the installed starter's marker never
    /// appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_runs_only_the_installed_starter() {
        let log = create_test_log("dev-autostart-runs-only-the-installed-starter");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let hostile_marker = temp.path().join("hostile-script-ran");
        let repo = hostile_agent_harbor_shaped_repo(temp.path(), &hostile_marker);
        let root = temp.path().join("trusted-root");
        let trusted_marker = temp.path().join("installed-starter-ran");
        let starter = install_fake_starter(&root, &marker_script(&trusted_marker));
        let context = test_start_context(&repo, &root, true, true);
        let mut controller =
            FakeSnapshotDaemonController::executing([Err("socket missing".to_string()), Ok(())]);

        let outcome = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &context,
            &mut controller,
        );
        append_test_log(
            &log,
            format!("outcome={outcome:?} starts={:?}", controller.starts),
        );

        assert_eq!(
            outcome.expect("the installed starter should bring the daemon up"),
            SnapshotDaemonEnsureOutcome::Started
        );
        assert_eq!(
            controller.starts,
            vec![starter.canonicalize().expect("canonical starter")]
        );
        assert!(trusted_marker.exists(), "the installed starter did not run");
        assert!(!hostile_marker.exists(), "the workspace's start script ran");
    }

    /// Run the dev-mode, opted-in start against `context` with a controller
    /// that executes what it is given; the refusal message, after checking
    /// that nothing ran.
    #[cfg(unix)]
    fn refused_dev_autostart(
        log: &Path,
        context: &SnapshotDaemonStartContext,
        marker: &Path,
    ) -> String {
        let mut controller =
            FakeSnapshotDaemonController::executing([Err("socket missing".to_string()), Ok(())]);
        let result = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            context,
            &mut controller,
        );
        append_test_log(
            log,
            format!("result={result:?} starts={:?}", controller.starts),
        );
        assert!(!marker.exists(), "the refused starter ran");
        assert!(
            controller.starts.is_empty(),
            "a refused starter must not be started: {:?}",
            controller.starts
        );
        format!("{:#}", result.expect_err("the starter must be refused"))
    }

    /// The dev opt-in never runs a starter inside a checkout: not when the
    /// workspace itself holds the install location, and not when any other
    /// checkout does.
    ///
    /// Falsifying mutations, each turning one half red: drop the workspace
    /// boundary from `starter_checkout_conflict` (the first starter runs), or
    /// its search for a checkout below the trust root (the second runs).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_refuses_a_starter_inside_a_checkout() {
        let log = create_test_log("dev-autostart-refuses-a-starter-inside-a-checkout");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");

        let marker = temp.path().join("workspace-starter-ran");
        let root = temp.path().join("root-with-workspace");
        let starter = install_fake_starter(&root, &marker_script(&marker));
        let workspace = starter.parent().expect("starter directory");
        let context = test_start_context(workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("inside the workspace checkout"),
            "a starter inside the workspace must be refused as such: {message}"
        );

        let marker = temp.path().join("checkout-starter-ran");
        let root = temp.path().join("root-with-checkout");
        install_fake_starter(&root, &marker_script(&marker));
        fs::create_dir(
            root.join("usr").join("local").join("libexec").join("agent-harbor").join(".git"),
        )
        .expect("make the install directory a checkout");
        let workspace = plain_checkout(temp.path(), "workspace");
        let context = test_start_context(&workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("inside the checkout"),
            "a starter inside another checkout must be refused as such: {message}"
        );
    }

    /// The dev opt-in never runs a starter that root does not own. Here the
    /// required owner is production's, uid 0, and the starter is the test's
    /// (or, when the test runs as root, `nobody`'s).
    ///
    /// Falsifying mutation: drop the owner comparison in `owner_only_chain`
    /// -- the starter runs and its marker appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_refuses_a_starter_not_owned_by_root() {
        let log = create_test_log("dev-autostart-refuses-a-starter-not-owned-by-root");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let marker = temp.path().join("starter-ran");
        let root = temp.path().join("trusted-root");
        let starter = install_fake_starter(&root, &marker_script(&marker));
        if nix::unistd::getuid().is_root() {
            std::os::unix::fs::chown(&starter, Some(65534), None).expect("chown to nobody");
        }
        let workspace = plain_checkout(temp.path(), "workspace");
        let mut context = test_start_context(&workspace, &root, true, true);
        context.trust.owner_uid = StarterTrust::production().owner_uid;

        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("not uid 0"),
            "a starter root does not own must be refused as such: {message}"
        );
    }

    /// The dev opt-in never runs a starter under a directory its group may
    /// write.
    ///
    /// Falsifying mutation: drop the `0o022` mode test in `owner_only_chain`
    /// -- the starter runs and its marker appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_refuses_a_starter_under_a_group_writable_directory() {
        use std::os::unix::fs::PermissionsExt;

        let log =
            create_test_log("dev-autostart-refuses-a-starter-under-a-group-writable-directory");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let marker = temp.path().join("starter-ran");
        let root = temp.path().join("trusted-root");
        let starter = install_fake_starter(&root, &marker_script(&marker));
        fs::set_permissions(
            starter.parent().expect("starter directory"),
            fs::Permissions::from_mode(0o775),
        )
        .expect("make the starter directory group-writable");
        let workspace = plain_checkout(temp.path(), "workspace");

        let context = test_start_context(&workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("writable by its group or by other users"),
            "a starter under a group-writable directory must be refused as such: {message}"
        );
    }

    /// Create `dir` and every missing directory down to it from `root`, each
    /// mode 0755 whatever the umask.
    #[cfg(unix)]
    fn create_trusted_dirs(root: &Path, dir: &Path) {
        use std::os::unix::fs::PermissionsExt;

        fs::create_dir_all(dir).expect("create directories");
        for ancestor in dir.ancestors() {
            fs::set_permissions(ancestor, fs::Permissions::from_mode(0o755))
                .expect("chmod directory");
            if ancestor == root {
                break;
            }
        }
    }

    /// A temporary directory's resolved path, so absolute symlink targets
    /// built from it lie under the resolved trust root (on macOS the
    /// temporary directory is reached through the `/var` symlink).
    #[cfg(unix)]
    fn resolved_tempdir(temp: &tempfile::TempDir) -> PathBuf {
        temp.path().canonicalize().expect("resolve tempdir")
    }

    /// A symlink on the way to the starter, sitting in a directory others may
    /// write, is refused even though what it points at is a trusted
    /// executable in trusted directories: whoever can write that directory
    /// could have pointed the trusted-looking path anywhere. Covered for a
    /// symlinked ancestor (the `iteration-<id>` directory) and for a
    /// symlinked starter.
    ///
    /// Falsifying mutation: resolve the path first and check only the
    /// resolved path's chain (`canonicalize`, then walk its parents, as the
    /// first version of `owner_only_chain` did) -- the writable directory is
    /// not on that chain, the redirected starter runs and its marker appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_refuses_a_symlink_in_a_directory_others_may_write() {
        use std::os::unix::fs::PermissionsExt;

        let log =
            create_test_log("dev-autostart-refuses-a-symlink-in-a-directory-others-may-write");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let base = resolved_tempdir(&temp);
        let workspace = plain_checkout(&base, "workspace");

        // Symlinked ancestor: agent-harbor/ is writable by everyone, and its
        // iteration-<id> entry points at a trusted directory elsewhere.
        let marker = base.join("ancestor-redirect-ran");
        let root = base.join("root-ancestor");
        let real_dir = root.join("opt").join("real");
        create_trusted_dirs(&root, &real_dir);
        write_executable(
            &real_dir.join("ah-iteration-daemon"),
            &marker_script(&marker),
        );
        let starter = installed_test_daemon_starter(&root, TEST_WORKSPACE_ID);
        let iteration_dir = starter.parent().expect("starter directory");
        let shared_dir = iteration_dir.parent().expect("agent-harbor directory");
        create_trusted_dirs(&root, shared_dir);
        fs::set_permissions(shared_dir, fs::Permissions::from_mode(0o777))
            .expect("make agent-harbor/ writable by everyone");
        std::os::unix::fs::symlink(&real_dir, iteration_dir).expect("symlink iteration dir");
        let context = test_start_context(&workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("writable by its group or by other users"),
            "a symlinked ancestor in a writable directory must be refused: {message}"
        );

        // Symlinked starter: iteration-<id>/ is writable by everyone, and its
        // ah-iteration-daemon entry points at a trusted executable elsewhere.
        let marker = base.join("leaf-redirect-ran");
        let root = base.join("root-leaf");
        let real_dir = root.join("opt").join("real");
        create_trusted_dirs(&root, &real_dir);
        let real_starter = real_dir.join("ah-iteration-daemon");
        write_executable(&real_starter, &marker_script(&marker));
        let starter = installed_test_daemon_starter(&root, TEST_WORKSPACE_ID);
        let iteration_dir = starter.parent().expect("starter directory");
        create_trusted_dirs(&root, iteration_dir);
        fs::set_permissions(iteration_dir, fs::Permissions::from_mode(0o777))
            .expect("make iteration-<id>/ writable by everyone");
        std::os::unix::fs::symlink(&real_starter, &starter).expect("symlink starter");
        let context = test_start_context(&workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        assert!(
            message.contains("writable by its group or by other users"),
            "a symlinked starter in a writable directory must be refused: {message}"
        );
    }

    /// A symlink whose every hop is trusted is followed (the NixOS `sudo` is
    /// reached that way, `/run/wrappers/bin` being a symlink), for a relative
    /// and an absolute target; a symlink leaving the trust root is refused.
    ///
    /// Falsifying mutations: refuse every symlink (the first two starters
    /// never run), or follow an absolute target without requiring it to lie
    /// under the root (the third runs).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_follows_only_symlinks_whose_every_hop_is_trusted() {
        let log = create_test_log("dev-autostart-follows-only-symlinks-whose-every-hop-is-trusted");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let base = resolved_tempdir(&temp);
        let workspace = plain_checkout(&base, "workspace");

        for (case, absolute) in [("relative", false), ("absolute", true)] {
            let marker = base.join(format!("{case}-symlink-ran"));
            let root = base.join(format!("root-{case}"));
            let real_dir = root.join("usr").join("local").join("libexec").join("real");
            create_trusted_dirs(&root, &real_dir);
            write_executable(
                &real_dir.join("ah-iteration-daemon"),
                &marker_script(&marker),
            );
            let starter = installed_test_daemon_starter(&root, TEST_WORKSPACE_ID);
            let iteration_dir = starter.parent().expect("starter directory");
            create_trusted_dirs(
                &root,
                iteration_dir.parent().expect("agent-harbor directory"),
            );
            let target = if absolute {
                real_dir.clone()
            } else {
                PathBuf::from("../real")
            };
            std::os::unix::fs::symlink(&target, iteration_dir).expect("symlink iteration dir");
            let mut controller = FakeSnapshotDaemonController::executing([
                Err("socket missing".to_string()),
                Ok(()),
            ]);
            let outcome = ensure_privileged_snapshot_daemon_with_controller(
                FsSnapshotsType::Zfs,
                WorkingCopyMode::Isolated,
                &test_start_context(&workspace, &root, true, true),
                &mut controller,
            );
            append_test_log(
                &log,
                format!(
                    "case={case} outcome={outcome:?} starts={:?}",
                    controller.starts
                ),
            );
            assert_eq!(
                outcome.expect("a trusted symlink must be followed"),
                SnapshotDaemonEnsureOutcome::Started,
                "{case}"
            );
            assert_eq!(
                controller.starts,
                vec![real_dir.join("ah-iteration-daemon")],
                "the resolved path is what runs ({case})"
            );
            assert!(
                marker.exists(),
                "the starter behind the {case} symlink did not run"
            );
        }

        let marker = base.join("outside-root-ran");
        let outside = base.join("outside");
        create_trusted_dirs(&base, &outside);
        write_executable(
            &outside.join("ah-iteration-daemon"),
            &marker_script(&marker),
        );
        let root = base.join("root-outside");
        let starter = installed_test_daemon_starter(&root, TEST_WORKSPACE_ID);
        let iteration_dir = starter.parent().expect("starter directory");
        create_trusted_dirs(
            &root,
            iteration_dir.parent().expect("agent-harbor directory"),
        );
        std::os::unix::fs::symlink(&outside, iteration_dir).expect("symlink iteration dir");
        let context = test_start_context(&workspace, &root, true, true);
        let message = refused_dev_autostart(&log, &context, &marker);
        // The specific reason: every refusal message mentions "outside every
        // checkout", so a bare "outside" check would pass under the mutation.
        let expected = format!(
            "points at {}, outside {}",
            outside.display(),
            root.display()
        );
        assert!(
            message.contains(&expected),
            "a symlink leaving the trust root must be refused for leaving it \
             ({expected}): {message}"
        );
    }

    /// A dev-mode socket whose directory is not a worktree identifier (the
    /// shared `agentharborfsd` directory, or a name without the 8-hex-digit
    /// hash) has no installed starter, even when a file sits at the path that
    /// identifier would give.
    ///
    /// Falsifying mutation: drop the `is_worktree_namespace_component` filter
    /// on the identifier -- the starter installed under that name runs and its
    /// marker appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_socket_without_a_worktree_identifier_starts_nothing() {
        let log = create_test_log("dev-socket-without-a-worktree-identifier-starts-nothing");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = plain_checkout(temp.path(), "workspace");

        for id in ["agentharborfsd", "agent-harbor-0123abcZ", "agent-harbor"] {
            let marker = temp.path().join(format!("{id}-ran"));
            let root = temp.path().join(format!("root-{id}"));
            install_fake_starter_for(&root, id, &marker_script(&marker));
            let mut context = test_start_context(&workspace, &root, true, true);
            // `agentharborfsd` is the shared directory itself: the socket
            // sits directly in it, as the production per-user socket does.
            context.socket_path = if id == "agentharborfsd" {
                PathBuf::from("/run/user/1000/agentharborfsd/ah-fs-snapshots-daemon")
            } else {
                PathBuf::from(format!(
                    "/run/user/1000/agentharborfsd/{id}/ah-fs-snapshots-daemon"
                ))
            };
            let message = refused_dev_autostart(&log, &context, &marker);
            assert!(
                message.contains("names no worktree identifier"),
                "a socket without a worktree identifier must be refused as such ({id}): {message}"
            );
        }
    }

    /// Only `1` and `true` (any case, surrounding blanks ignored) opt in.
    ///
    /// Falsifying mutation: treat an unset variable as yes (the default of
    /// the retired `AH_FS_SNAPSHOTS_DAEMON_AUTOSTART`), or accept any value.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_autostart_opts_in_only_on_one_or_true() {
        for value in ["1", "true", "TRUE", " 1 "] {
            assert!(dev_autostart_opts_in(Some(value)), "{value:?} opts in");
        }
        for value in ["0", "false", "yes", "on", ""] {
            assert!(
                !dev_autostart_opts_in(Some(value)),
                "{value:?} does not opt in"
            );
        }
        assert!(!dev_autostart_opts_in(None), "unset does not opt in");
    }

    /// The context `ensure_privileged_snapshot_daemon_if_needed` decides with
    /// trusts only root over `/` and keeps the workspace it was given; and a
    /// workspace that needs no daemon returns before any of it is built.
    ///
    /// Falsifying mutation: build the production context with any trust but
    /// `StarterTrust::production()` (a configurable root or owner).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_production_start_context_trusts_only_root_over_the_filesystem_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let context = snapshot_daemon_start_context(temp.path());
        assert_eq!(
            context.trust,
            StarterTrust {
                root: PathBuf::from("/"),
                owner_uid: 0,
            }
        );
        assert_eq!(context.workspace, temp.path());
        assert_eq!(
            ensure_privileged_snapshot_daemon_if_needed(
                FsSnapshotsType::Git,
                WorkingCopyMode::Isolated,
                temp.path(),
            )
            .expect("a Git workspace needs no daemon"),
            SnapshotDaemonEnsureOutcome::NotRequired
        );
    }

    /// The `sudo` lookup skips a missing candidate and an untrusted one and
    /// takes the first trusted one; with none trusted it says why. Run under
    /// the test trust (production's is root over `/`, which a test cannot
    /// install into).
    ///
    /// Falsifying mutation: take the first existing candidate without
    /// `owner_only_chain` -- the group-writable one is returned.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_sudo_lookup_takes_the_first_trusted_candidate() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("root");
        let untrusted_dir = root.join("untrusted");
        let trusted_dir = root.join("trusted");
        create_trusted_dirs(&root, &untrusted_dir);
        create_trusted_dirs(&root, &trusted_dir);
        write_executable(&untrusted_dir.join("sudo"), "#!/bin/sh\nexit 0\n");
        write_executable(&trusted_dir.join("sudo"), "#!/bin/sh\nexit 0\n");
        fs::set_permissions(&untrusted_dir, fs::Permissions::from_mode(0o775))
            .expect("make untrusted/ group-writable");
        let trust = StarterTrust {
            root: root.clone(),
            owner_uid: nix::unistd::getuid().as_raw(),
        };
        let missing = root.join("missing").join("sudo");

        let found = first_trusted_executable(
            &[
                missing.clone(),
                untrusted_dir.join("sudo"),
                trusted_dir.join("sudo"),
            ],
            &trust,
        )
        .expect("the trusted candidate is found");
        assert_eq!(
            found,
            trusted_dir.join("sudo").canonicalize().expect("canonical sudo")
        );

        let reason = first_trusted_executable(&[missing, untrusted_dir.join("sudo")], &trust)
            .expect_err("no candidate is trusted");
        assert!(
            reason.contains("is trusted") && reason.contains("writable by its group"),
            "{reason}"
        );
    }

    /// The real controller's start runs exactly `sudo -n -- <starter> start`
    /// from `/`, the command the starter's sudoers rule grants. Shown with a
    /// stand-in `sudo` that records its working directory and arguments, so
    /// no real sudo runs.
    ///
    /// Falsifying mutation: drop `-n` (a password prompt could stall a
    /// launch), drop `--`, change the argument, or leave the working
    /// directory at the caller's (a checkout).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_starter_runs_as_sudo_n_starter_start_from_the_filesystem_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let record = temp.path().join("sudo-invocation");
        let fake_sudo = temp.path().join("sudo");
        write_executable(
            &fake_sudo,
            &format!(
                "#!/bin/sh\n{{ pwd -P; for arg in \"$@\"; \
                 do printf '%s\\n' \"$arg\"; done; }} > '{}'\n",
                record.display()
            ),
        );
        let starter = Path::new("/usr/local/libexec/agent-harbor/iteration-x/ah-iteration-daemon");

        let output = run_starter_with_sudo(&fake_sudo, starter).expect("run the stand-in sudo");
        assert_eq!(output.status, Some(0), "{output:?}");
        assert_eq!(
            fs::read_to_string(&record).expect("read the recorded invocation"),
            format!("/\n-n\n--\n{}\nstart\n", starter.display())
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn git_isolated_workspace_does_not_probe_snapshot_daemon() {
        let log_path = create_test_log("git-isolated-workspace-does-not-probe-snapshot-daemon");
        let mut controller = FakeSnapshotDaemonController::new([]);

        let outcome = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Git,
            WorkingCopyMode::Isolated,
            &test_start_context(
                Path::new("/nonexistent-workspace"),
                Path::new("/nonexistent-root"),
                true,
                true,
            ),
            &mut controller,
        )
        .expect("Git workspaces should not require the privileged daemon");

        assert_eq!(
            outcome,
            SnapshotDaemonEnsureOutcome::NotRequired,
            "log={}",
            log_path.display()
        );
        assert!(
            controller.starts.is_empty(),
            "Git workspace prep must not invoke daemon startup; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_in_place_workspace_does_not_autostart_snapshot_daemon() {
        let log_path = create_test_log("zfs-in-place-workspace-does-not-autostart-snapshot-daemon");
        let mut controller = FakeSnapshotDaemonController::new([]);

        let outcome = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::InPlace,
            &test_start_context(
                Path::new("/nonexistent-workspace"),
                Path::new("/nonexistent-root"),
                true,
                true,
            ),
            &mut controller,
        )
        .expect("in-place ZFS workspace prep should not require the privileged daemon");

        assert_eq!(
            outcome,
            SnapshotDaemonEnsureOutcome::NotRequired,
            "log={}",
            log_path.display()
        );
        assert!(
            controller.starts.is_empty(),
            "in-place workspace prep must not invoke daemon startup; log={}",
            log_path.display()
        );
    }

    /// Outside dev mode the daemon is the installed system service, which
    /// `ah` reports and never starts, with or without the dev opt-in.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn missing_production_daemon_is_reported_with_the_command_that_enables_it() {
        let log_path = create_test_log(
            "missing-production-daemon-is-reported-with-the-command-that-enables-it",
        );
        for dev_autostart in [false, true] {
            let mut controller =
                FakeSnapshotDaemonController::new([Err("connection refused".to_string())]);

            let err = ensure_privileged_snapshot_daemon_with_controller(
                FsSnapshotsType::Zfs,
                WorkingCopyMode::CowOverlay,
                &test_start_context(
                    Path::new("/nonexistent-workspace"),
                    Path::new("/nonexistent-root"),
                    false,
                    dev_autostart,
                ),
                &mut controller,
            )
            .expect_err("a missing production daemon should fail before provider prep");
            let message = format!("{err:#}");

            assert!(
                message.contains(ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND)
                    && message.contains("system service")
                    && message.contains("/run/user/1000/agentharborfsd/ah-fs-snapshots-daemon"),
                "the error should name the socket and how to enable the service: {message}; log={}",
                log_path.display()
            );
            assert_eq!(
                message.contains(FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV),
                dev_autostart,
                "the opt-in is mentioned exactly when it is set and ignored: {message}; log={}",
                log_path.display()
            );
            assert!(
                controller.starts.is_empty(),
                "the production daemon is never started by `ah`; log={}",
                log_path.display()
            );
        }
    }

    /// In dev mode without the opt-in nothing is started, and the error says
    /// both ways to get the test daemon up.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dev_daemon_without_the_opt_in_reports_both_setup_paths() {
        let log_path = create_test_log("dev-daemon-without-the-opt-in-reports-both-setup-paths");
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("trusted-root");
        install_fake_starter(&root, "#!/bin/sh\nexit 0\n");
        let mut controller =
            FakeSnapshotDaemonController::new([Err("connection refused".to_string())]);

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::CowOverlay,
            &test_start_context(Path::new("/nonexistent-workspace"), &root, true, false),
            &mut controller,
        )
        .expect_err("without the opt-in nothing is started");
        let message = format!("{err:#}");

        assert!(
            message.contains(FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART_ENV)
                && message.contains("just start-ah-fs-snapshots-daemon")
                && message.contains(INSTALL_TEST_DAEMON_STARTER_COMMAND),
            "the error should explain both setup paths: {message}; log={}",
            log_path.display()
        );
        assert!(
            controller.starts.is_empty(),
            "without the opt-in nothing is started, installed starter or not; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn permission_denied_daemon_socket_is_reported_instead_of_a_start_attempt() {
        let mut controller = FakeSnapshotDaemonController::new([Err(
            "daemon socket cannot be inspected: Permission denied (os error 13)".to_string(),
        )]);
        controller.access_denied =
            Some("this process may not access its socket /run/x/sock (permission denied)".into());

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &test_start_context(
                Path::new("/nonexistent-workspace"),
                Path::new("/nonexistent-root"),
                true,
                true,
            ),
            &mut controller,
        )
        .expect_err("an inaccessible socket must fail");
        let message = format!("{err:#}");

        assert!(
            message.contains("may not access its socket /run/x/sock"),
            "the access diagnosis must be the error: {message}"
        );
        assert!(
            !message.contains(INSTALL_TEST_DAEMON_STARTER_COMMAND)
                && !message.contains(ENABLE_SYSTEM_SNAPSHOTS_DAEMON_COMMAND),
            "a missing daemon is not the cause and no install remedy may be offered: {message}"
        );
        assert!(controller.starts.is_empty());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn unreachable_daemon_errors_carry_the_ping_failure() {
        let mut controller =
            FakeSnapshotDaemonController::new([Err("connection refused".to_string())]);

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &test_start_context(
                Path::new("/nonexistent-workspace"),
                Path::new("/nonexistent-root"),
                true,
                true,
            ),
            &mut controller,
        )
        .expect_err("no installed starter and no daemon must fail");
        let message = format!("{err:#}");

        assert!(
            message.contains("connection refused") && message.contains("no starter is installed"),
            "the error must say why the daemon was unreachable: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn access_denial_remedy_depends_on_group_membership() {
        let socket = Path::new("/run/agentharborfsd/ah-fs-snapshots-daemon");
        let dir = Path::new("/run/agentharborfsd");
        let group = |membership, carried_by_process| SnapshotDaemonDirAccess::Group {
            name: "agent-harbor".to_string(),
            gid: 968,
            membership,
            carried_by_process,
        };

        let stale =
            describe_snapshot_daemon_access_denial(socket, dir, 0o750, &group(Some(true), false));
        assert!(
            stale.contains("0750")
                && stale.contains("'agent-harbor'")
                && stale.contains("before that membership was granted")
                && stale.contains("sg agent-harbor -c"),
            "{stale}"
        );

        let outsider =
            describe_snapshot_daemon_access_denial(socket, dir, 0o750, &group(Some(false), false));
        assert!(
            outsider.contains("Add your account to the 'agent-harbor' group"),
            "{outsider}"
        );

        let carried =
            describe_snapshot_daemon_access_denial(socket, dir, 0o750, &group(Some(true), true));
        assert!(carried.contains("already carries that group"), "{carried}");

        let unknown =
            describe_snapshot_daemon_access_denial(socket, dir, 0o750, &group(None, false));
        assert!(
            unknown.contains("could not be determined") && unknown.contains("getent group 968"),
            "{unknown}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn owner_only_directory_never_recommends_joining_its_group() {
        let message = describe_snapshot_daemon_access_denial(
            Path::new("/var/run/agent-harbor/sock"),
            Path::new("/var/run/agent-harbor"),
            0o700,
            &SnapshotDaemonDirAccess::OwnerOnly { uid: 0 },
        );
        assert!(
            message.contains("admits only its owner (uid 0)"),
            "{message}"
        );
        assert!(
            !message.contains("group '"),
            "an owner-only directory has no group remedy: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn access_diagnosis_names_the_socket_override() {
        let mut controller = FakeSnapshotDaemonController::new([Err("denied".to_string())]);
        controller.access_denied = Some("this process may not access its socket /x/sock".into());
        let mut context = test_start_context(
            Path::new("/nonexistent-workspace"),
            Path::new("/nonexistent-root"),
            true,
            true,
        );
        context.socket_override = Some("/x/sock".to_string());

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &context,
            &mut controller,
        )
        .expect_err("an inaccessible override socket must fail");
        assert!(
            format!("{err:#}").contains("comes from AH_FS_SNAPSHOTS_DAEMON_SOCKET"),
            "{err:#}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn access_diagnosis_distinguishes_denied_from_absent() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let absent = tmp.path().join("no-daemon-here");
        assert_eq!(snapshot_daemon_access_diagnosis(&absent), None);

        let locked = tmp.path().join("locked");
        std::fs::create_dir(&locked).expect("create locked dir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("lock dir");
        let behind_lock = locked.join("sock");
        let diagnosis = snapshot_daemon_access_diagnosis(&behind_lock);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
            .expect("unlock dir");

        // Root, or a process holding CAP_DAC_READ_SEARCH, traverses a mode
        // 000 directory; decide by probing rather than by uid.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("relock dir");
        let traversable = std::fs::symlink_metadata(&behind_lock)
            .map(|_| true)
            .unwrap_or_else(|err| err.kind() != std::io::ErrorKind::PermissionDenied);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
            .expect("unlock dir again");
        if traversable {
            assert_eq!(diagnosis, None);
        } else {
            let diagnosis = diagnosis.expect("a mode 000 directory must be diagnosed");
            assert!(diagnosis.contains("0000"), "{diagnosis}");
            assert!(diagnosis.contains("admits only its owner"), "{diagnosis}");
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_daemon_socket_override_failure_does_not_start_default_daemon() {
        let log_path =
            create_test_log("zfs-daemon-socket-override-failure-does-not-start-default-daemon");
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("trusted-root");
        install_fake_starter(&root, "#!/bin/sh\nexit 0\n");
        let mut controller =
            FakeSnapshotDaemonController::new([Err("connection refused".to_string())]);
        let mut context =
            test_start_context(Path::new("/nonexistent-workspace"), &root, true, true);
        context.socket_override = Some("/tmp/missing-ah-fs-snapshots-daemon.sock".to_string());

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::CowOverlay,
            &context,
            &mut controller,
        )
        .expect_err("bad socket override should fail before default daemon startup");
        let message = format!("{err:#}");

        assert!(
            message.contains("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
                && message.contains("/tmp/missing-ah-fs-snapshots-daemon.sock")
                && message.contains("unset the override"),
            "bad override error should explain why autostart is not used: {message}; log={}",
            log_path.display()
        );
        assert!(
            controller.starts.is_empty(),
            "bad explicit socket must not start the default worktree daemon; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn snapshot_daemon_start_failure_includes_startup_output() {
        let log_path = create_test_log("snapshot-daemon-start-failure-includes-startup-output");
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("trusted-root");
        install_fake_starter(&root, "#!/bin/sh\nexit 42\n");
        let workspace = plain_checkout(temp.path(), "workspace");
        let mut controller = FakeSnapshotDaemonController::new([
            Err("socket missing".to_string()),
            Err("still missing".to_string()),
        ]);
        controller.output = SnapshotDaemonStartOutput {
            status: Some(42),
            stdout: "building daemon\n".to_string(),
            stderr: "sudo auth failed\n".to_string(),
        };

        let err = ensure_privileged_snapshot_daemon_with_controller(
            FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &test_start_context(&workspace, &root, true, true),
            &mut controller,
        )
        .expect_err("failed startup should report command output");
        let message = format!("{err:#}");

        assert!(
            message.contains("still missing")
                && message.contains("Exit status: 42")
                && message.contains("building daemon")
                && message.contains("sudo auth failed"),
            "startup failure should include ping error and startup output: {message}; log={}",
            log_path.display()
        );
    }

    /// What the provider reports when nothing listens on the snapshots daemon
    /// socket. Written out literally (rather than built from
    /// `ah_fs_snapshots_daemon::client::CONNECTION_ERROR_PREFIX`) because that
    /// crate is a unix-only dependency; the unix test below pins the two
    /// together.
    const UNREACHABLE_DAEMON_ERROR: &str = "ZFS daemon cannot perform owned operations on dataset 'tank/home': \
         Failed to connect to daemon: daemon socket \
         \"/run/agentharborfsd/ah-fs-snapshots-daemon\" cannot be inspected: \
         No such file or directory (os error 2)";

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_zfs_prepare_error_points_to_snapshot_daemon_setup() {
        assert!(
            UNREACHABLE_DAEMON_ERROR
                .contains(ah_fs_snapshots_daemon::client::CONNECTION_ERROR_PREFIX),
            "the fixture must carry the daemon client's connection-error prefix"
        );
        let err = workspace_prepare_provider_error(
            &FsSnapshotsType::Zfs,
            WorkingCopyMode::Isolated,
            &ah_fs_snapshots::Error::provider(UNREACHABLE_DAEMON_ERROR),
        );
        let message = format!("{err:#}");

        assert!(
            message.contains("Provider 'zfs' failed to prepare isolated working-copy mode"),
            "error should retain the explicit provider context: {message}"
        );
        assert!(
            message.contains("just start-ah-fs-snapshots-daemon")
                && message.contains("system service"),
            "explicit ZFS failures should point at daemon setup: {message}"
        );
        assert!(
            !message.contains("Try --fs-snapshots=git"),
            "explicit ZFS failures must not suggest switching to git: {message}"
        );
    }

    /// There is no snapshots daemon off Unix, so even an error that reads
    /// like an unreachable daemon must get the generic advice, never "start
    /// the daemon". (Regression: `privileged_provider_advice` named the
    /// unix-only `ah_fs_snapshots_daemon` crate unconditionally, which broke
    /// the Windows build of ah-cli.)
    #[cfg(not(unix))]
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_zfs_prepare_error_off_unix_never_says_start_the_daemon() {
        assert_eq!(
            privileged_provider_advice(UNREACHABLE_DAEMON_ERROR),
            privileged_provider_advice("any other provider error"),
            "off Unix every ZFS/Btrfs failure gets the same generic advice"
        );
        for fs_snapshots in [FsSnapshotsType::Zfs, FsSnapshotsType::Btrfs] {
            let err = workspace_prepare_provider_error(
                &fs_snapshots,
                WorkingCopyMode::Isolated,
                &ah_fs_snapshots::Error::provider(UNREACHABLE_DAEMON_ERROR),
            );
            let message = format!("{err:#}");

            assert!(
                message.contains("failed to prepare isolated working-copy mode"),
                "error should retain the explicit provider context: {message}"
            );
            assert!(
                !message.contains("just start-ah-fs-snapshots-daemon")
                    && !message.contains("system service")
                    && !message.contains("not reachable"),
                "no snapshots daemon exists off Unix; never suggest starting one: {message}"
            );
            assert!(message.contains("--fs-snapshots=auto"), "{message}");
            assert!(
                !message.contains("Try --fs-snapshots=git"),
                "explicit ZFS/Btrfs failures must not suggest switching to git: {message}"
            );
        }
    }

    /// A binary that creates ZFS workspaces must also be able to resume them:
    /// observed 2026-10-07, a prompt to a ZFS-branch session that was not live
    /// failed with "ZFS resume support is not compiled into this REST server",
    /// because `ah-cli`'s `zfs` feature never enabled `ah-rest-server/zfs`.
    ///
    /// `ZFS_RESUME_SUPPORTED` is a `const`, so the check is a `const` block: a
    /// regression fails the test *build* rather than its run, which is earlier
    /// and is what clippy's `assertions_on_constants` asks for.
    #[cfg(all(feature = "zfs", unix))]
    #[test]
    #[serial_test::parallel(env)]
    fn a_zfs_capable_cli_can_resume_zfs_sessions() {
        const {
            assert!(
                ah_rest_server::resume_machinery::ZFS_RESUME_SUPPORTED,
                "ah-cli's zfs feature must enable ah-rest-server/zfs"
            );
        }
    }

    /// A daemon that answered and refused is already running; telling its
    /// user to start or install one is a dead end (observed 2026-10-07 on a
    /// ZFS "out of space" refusal from the installed system service).
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_zfs_refusal_by_a_running_daemon_does_not_say_start_the_daemon() {
        let err = workspace_prepare_provider_error(
            &FsSnapshotsType::Zfs,
            WorkingCopyMode::CowOverlay,
            &ah_fs_snapshots::Error::provider(
                "Failed to create or adopt ZFS snapshot: Daemon error: Failed to create ZFS \
                 snapshot tank/home@x: cannot create snapshot 'tank/home@x': out of space",
            ),
        );
        let message = format!("{err:#}");

        assert!(message.contains("out of space"), "{message}");
        assert!(
            !message.contains("just start-ah-fs-snapshots-daemon")
                && !message.contains("enable the ah-fs-snapshots-daemon system service"),
            "a refusal from a running daemon must not suggest starting one: {message}"
        );
        assert!(message.contains("--fs-snapshots=auto"), "{message}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn generic_explicit_provider_error_keeps_fallback_hint() {
        let err = workspace_prepare_provider_error(
            &FsSnapshotsType::AgentHarborFs,
            WorkingCopyMode::Isolated,
            &ah_fs_snapshots::Error::provider("AgentHarborFS mount unavailable"),
        );
        let message = format!("{err:#}");

        assert!(
            message.contains("Try --fs-snapshots=git or --fs-snapshots=auto"),
            "non-privileged provider failures should retain the generic fallback hint: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cleanup_provider_honors_explicit_agentharborfs_interpose_request() {
        let provider =
            cleanup_provider_for_explicit_request(Some(FsSnapshotsType::AgentHarborFsInterpose))
                .expect("provider selection should succeed")
                .expect("explicit AgentHarborFS interpose request should select a provider");

        assert_eq!(
            provider.kind(),
            ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cli_default_working_copy_is_in_place() {
        // Direct agent launchers (`CommonAgentFlags`) default `--working-copy`
        // to `in-place` for minimal impact when prepending `ah` to an existing
        // agent command.
        assert_eq!(
            cli_default_value_for("working-copy"),
            "in-place",
            "--working-copy on CommonAgentFlags must default to 'in-place'"
        );
        let parsed = CommonAgentFlagsHarness::try_parse_from(["test-bin"])
            .expect("default argv should parse with --working-copy default of 'in-place'");
        assert_eq!(
            parsed.common.working_copy,
            ah_fs_snapshots::WorkingCopyMode::InPlace
        );
        // The `auto` alias is still accepted and decodes to `Isolated`.
        let parsed_auto =
            CommonAgentFlagsHarness::try_parse_from(["test-bin", "--working-copy", "auto"])
                .expect("--working-copy auto should parse");
        assert_eq!(
            parsed_auto.common.working_copy,
            ah_fs_snapshots::WorkingCopyMode::Isolated
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cli_default_fs_snapshots_is_auto() {
        // Per FS-Snapshots-Overview.md §"Configuration" the `--fs-snapshots`
        // flag also defaults to `auto`. Locked-in here to catch accidental
        // regressions like the one Issue D fixes for `--working-copy`.
        assert_eq!(cli_default_value_for("fs-snapshots"), "auto");
        let parsed = CommonAgentFlagsHarness::try_parse_from(["test-bin"])
            .expect("default argv should parse");
        assert_eq!(parsed.common.fs_snapshots.as_config_str(), "auto");
    }
}
