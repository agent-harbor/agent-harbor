// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A review run **is a session**, and its reviewers are that session's children
//! (`milestones/2026-09-26-Agent-Notification-Channel.milestones.org` § M8).
//!
//! ## What this closes
//!
//! `ah review` used to identify a run by its run directory's name and register
//! no session at all. The measurable consequence: with a run id,
//! `ah session show|timeline|files|logs` all answered RFC 7807 404s, while
//! `ah session report` worked — because it is a flat file store keyed by the id
//! rather than a `sessions` lookup, and its argument documentation said in so
//! many words that a run id was a second id namespace. So the one id a
//! spawning command handed a supervising agent worked with exactly one of the
//! commands that take an id.
//!
//! That was tolerable while `ah review` ran in the foreground, because the
//! caller was holding the run. It stops being tolerable the moment the run is
//! detached: then its id is the *only* thing the caller has.
//!
//! ## Which database, and why that one
//!
//! The **caller's** unified daemon database
//! ([`ah_local_db::Database::default_daemon_path`]), which is:
//!
//!   * the database `ah session show` reaches, because the local daemon serves
//!     from it;
//!   * the database the agent notification channel publishes into
//!     ([`crate::session_progress::ProgressChannel`]);
//!   * the directory the run's stored report already lives beside
//!     ([`crate::session_report::reports_dir`]).
//!
//! Deliberately **not** the run's own recording-daemon database under
//! `<run-dir>/recording-daemon/`. That one is run-scoped and disappears with a
//! `cargo clean` of the repository's `target/`, and nothing the caller types
//! resolves against it. The reviewers' *agent recordings* stay there — that is
//! what it is for — and each child session row points at the reviewer's console
//! log and workspace so a reader can get from the run's session graph to the
//! recording.
//!
//! ## Two identities per reviewer, stated plainly
//!
//! A reviewer has a session inside the run's recording daemon (the agent
//! recording's own id) and a **child row here** whose id is derived from the run
//! id and the reviewer's role name. They are not the same id and this module
//! does not pretend otherwise: the child row is the *run's* record of one
//! worker, which is what the parent's terminal state is derived from, and it is
//! stable across a restart because it is derived rather than minted.
//!
//! ## Failure is never fatal to the review
//!
//! Every method here is best-effort and reports rather than propagating. A
//! review that completed must not be turned into a failure because a session
//! row could not be written. The failures are printed to **stderr** as well as
//! logged, because "the id you were handed is not resolvable" is something the
//! caller has to be told at the time, not something to discover later from a
//! 404.

// A review run's registration reports to the operator on stderr, on purpose:
// see `ReviewRunSessions::complain`.
#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use ah_core::db::DatabaseManager;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateTaskParams, SessionRecord, SpawnParentage, TaskId, TaskLaunchParamsRecord, TaskStore,
    TenantContext,
};
use ah_notification_routing::TerminalOutcome;
use tracing::warn;

/// The status a run's session row carries while it is going.
const STATUS_RUNNING: &str = "running";

/// One reviewer's child session id, derived from the run id and the role name.
///
/// Derived rather than minted so it survives a restart and so a reader can tell
/// at a glance which run a child belongs to. The separator is `.` because
/// [`crate::session_report::report_path`] already admits it in an id and a run
/// id is a UUID, which contains none — so the split point is unambiguous, while
/// `-` would be ambiguous against reviewer names that contain one
/// (`security-injection`).
#[must_use]
pub fn reviewer_child_session_id(run_id: &str, reviewer: &str) -> String {
    format!("{run_id}.{reviewer}")
}

/// Handle on the caller's session database, for one review run.
pub struct ReviewRunSessions {
    db: DatabaseManager,
    run_id: String,
    /// Whether the parent's terminal state has already been decided.
    ///
    /// The fan-out path decides it itself, because only it knows whether every
    /// child's resources were released; `ReviewInvocation::run` then has to
    /// finish the parent for every *other* path — a setup failure, an in-place
    /// review — without overwriting the decision the fan-out already made. One
    /// flag answers that, rather than the caller re-deriving "did the fan-out
    /// get far enough?" from the execution mode and the error, which is how the
    /// parent of a fan-out that died during setup came to be left `running`
    /// forever.
    parent_decided: std::sync::atomic::AtomicBool,
    /// The reviewers registered as this run's children.
    ///
    /// Held because the parent's terminal state must not be written over a
    /// child still claiming to run (`specs/Task-Resource-Management.md` §6),
    /// and [`Self::finish_run`] is the one place that writes it. Knowing the
    /// child set there is what lets that one place enforce the ordering for
    /// **every** caller, instead of each failure path in `ah review`
    /// remembering to finish the children first — which is a list that grows
    /// with every `?` added between registration and the reviewer loop.
    reviewers: std::sync::Mutex<Vec<String>>,
}

impl ReviewRunSessions {
    /// Open the caller's daemon database, creating and migrating it if needed.
    ///
    /// Unlike [`crate::session_progress::ProgressChannel::attach`], which
    /// declines to conjure a database because a producer is not a schema owner,
    /// this **does** create one: a session row is the run's identity rather
    /// than a notification, and a machine that has never started a daemon must
    /// still be able to hand back an id that resolves.
    pub async fn open(run_id: &str) -> Option<Self> {
        let path = match ah_local_db::Database::default_daemon_path() {
            Ok(path) => path,
            Err(error) => {
                Self::complain(format_args!(
                    "could not determine the Agent Harbor daemon database path, so this run \
                     registers no session and `ah session show {run_id}` will not resolve it: \
                     {error:#}"
                ));
                return None;
            }
        };
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                Self::complain(format_args!(
                    "could not create {} for the session database, so this run registers no \
                     session: {error:#}",
                    parent.display()
                ));
                return None;
            }
        }
        let url = format!("sqlite:{}", path.display());
        match DatabaseManager::with_path(&url).await {
            Ok(db) => Some(Self {
                db,
                run_id: run_id.to_string(),
                parent_decided: std::sync::atomic::AtomicBool::new(false),
                reviewers: std::sync::Mutex::new(Vec::new()),
            }),
            Err(error) => {
                Self::complain(format_args!(
                    "could not open the session database at {url}, so this run registers no \
                     session and `ah session show {run_id}` will not resolve it: {error:#}"
                ));
                None
            }
        }
    }

    /// Open a specific database rather than the caller's default one.
    ///
    /// [`Self::open`] is the production path; this exists so a test can drive
    /// the real registration against a database it controls, without setting
    /// process-wide environment variables that would leak into every other test
    /// sharing the binary — the same seam, and the same reasoning, as
    /// [`crate::session_progress::ProgressChannel::with_queue`].
    pub async fn with_database_path(path: &Path, run_id: &str) -> Option<Self> {
        let url = format!("sqlite:{}", path.display());
        match DatabaseManager::with_path(&url).await {
            Ok(db) => Some(Self {
                db,
                run_id: run_id.to_string(),
                parent_decided: std::sync::atomic::AtomicBool::new(false),
                reviewers: std::sync::Mutex::new(Vec::new()),
            }),
            Err(error) => {
                Self::complain(format_args!(
                    "could not open the session database at {url}: {error:#}"
                ));
                None
            }
        }
    }

    /// The parent session id, which is the run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Register the run as a session whose id is the run id.
    ///
    /// Called before any reviewer is launched — and, on the detached path,
    /// before the launching process returns — so the id printed in the spawn
    /// announcement resolves from the moment it is printed.
    pub async fn register_run(
        &self,
        summary: &str,
        repo_root: &Path,
        agent: AgentSoftware,
        reviewers: &[String],
    ) {
        // The `tasks` row first: `sessions.task_id` references it, and without
        // it `ah session show` renders the run's prompt as "Unknown task".
        let task_id = TaskId::from_string(self.run_id.clone());
        let tenant = TenantContext::default();
        let tasks = TaskStore::new(self.db.database().pool(), &tenant);
        // Asked for first, because a **detached** run registers twice: once in
        // the launcher, so the id it prints resolves before it returns, and
        // again in the child, which re-runs the same registration. `create` is
        // an insert, so the second call violates `tasks.id` — and treating that
        // as a failure made the child rewrite the session row with a NULL
        // `task_id`, dropping the link the launcher had just established.
        let already_recorded = matches!(tasks.get(&task_id).await, Ok(Some(_)));
        let task_id = if already_recorded {
            Some(self.run_id.clone())
        } else {
            match tasks
                .create(&CreateTaskParams {
                    id: Some(task_id.clone()),
                    prompt: review_task_prompt(summary, reviewers),
                    workspace_path: Some(repo_root.to_string_lossy().to_string()),
                    created_by_user_id: None,
                })
                .await
            {
                Ok(_) => Some(self.run_id.clone()),
                Err(error) => {
                    // Not fatal, and not silent: the session row is still worth
                    // writing without a task, because the id resolving matters
                    // more than the prompt being rendered.
                    warn!(
                        component = "ah-cli",
                        operation = "review_session",
                        run_id = %self.run_id,
                        "could not record the review run's task row: {error:#}"
                    );
                    None
                }
            }
        };

        let has_task = task_id.is_some();
        let record = SessionRecord {
            task_id,
            role: Some("review-run".to_string()),
            status: STATUS_RUNNING.to_string(),
            workspace_path: Some(repo_root.to_string_lossy().to_string()),
            agent_config: agent_config_json(agent),
            runtime_config: Some(
                serde_json::json!({
                    "unit": "review",
                    "worker_noun": "reviewers",
                    "reviewers": reviewers,
                })
                .to_string(),
            ),
            ..blank_record(&self.run_id)
        };
        self.upsert(&record, "the review run's parent session").await;

        // The REST session projection reads a session's prompt out of the
        // *legacy* task-launch-params table, not out of `tasks`
        // (`DatabaseSessionStore::load_persisted_session_from_db`), so a run
        // that writes only the `tasks` row shows up as "Unknown task" in
        // `ah session show`. `ah task` writes both; so does this.
        //
        // AFTER the session row, because `task_launch_params.session_id`
        // references it — writing this first is a foreign-key violation, and
        // the only symptom is the prompt silently staying "Unknown task".
        //
        // Written only on the FIRST registration, because its id is an
        // autoincrement rather than the run id: a detached run registers twice
        // (launcher, then child) and an unguarded insert would leave two rows
        // for one session.
        if has_task && !already_recorded {
            let launch = TaskLaunchParamsRecord {
                id: 0,
                session_id: self.run_id.clone(),
                prompt: review_task_prompt(summary, reviewers),
                repo_url: None,
                branch: None,
                commit: None,
                delivery: Some("local".to_string()),
                instances: Some(reviewers.len() as i64),
                labels: None,
                browser_automation: 0,
                browser_profile: None,
                chatgpt_username: None,
                codex_workspace: None,
            };
            if let Err(error) = self.db.create_task_record(&launch).await {
                warn!(
                    component = "ah-cli",
                    operation = "review_session",
                    run_id = %self.run_id,
                    "could not record the review run's launch parameters: {error:#}"
                );
            }
        }
    }

    /// Register every reviewer of a run as a child of it.
    ///
    /// ## Why this exists separately from [`Self::register_reviewer`]
    ///
    /// Not as a convenience loop. It exists so that "a review run's reviewers
    /// are its children" is recorded at a point in `ah review` that **every**
    /// execution shape passes through, rather than inside one of them.
    ///
    /// It was inside one of them. `register_reviewer` had exactly one call
    /// site, in `run_prepared_reviewers`, and
    /// `ReviewExecution::uses_prepared_workspaces` is
    /// `concurrent_sessions > 1 || working_copy != InPlace`. So a review run
    /// with one reviewer in the caller's own checkout — which is
    /// `ah review`'s DEFAULT shape
    /// (`default_review_execution_runs_in_place_sequentially`) — registered the
    /// run's own session and *no children at all*. A `children` query over
    /// that state answers "no children" for a run that fanned out, confidently
    /// and wrongly, which is the single failure milestone M2's goal forbids.
    ///
    /// Called before the execution shape is branched on, so omitting a path is
    /// not something a future reviewer can do by adding one.
    ///
    /// ## The workspace it records, and why it is overwritten later
    ///
    /// `workspace` is the caller's checkout, which is where an in-place
    /// reviewer genuinely runs. The prepared-workspaces path calls
    /// [`Self::register_reviewer`] again, per plan, once the clones exist and
    /// before any reviewer is launched — the same upsert, with the real
    /// workspace and console log. One method writes a reviewer row; two
    /// callers supply what they know.
    pub async fn register_reviewers(
        &self,
        reviewers: &[String],
        workspace: &Path,
        agent: AgentSoftware,
    ) {
        // Remembered before the rows are written, so that a registration which
        // partly failed still leaves [`Self::finish_run`] able to refuse to
        // mark the parent terminal over a child it did manage to write.
        if let Ok(mut known) = self.reviewers.lock() {
            for reviewer in reviewers {
                if !known.iter().any(|existing| existing == reviewer) {
                    known.push(reviewer.clone());
                }
            }
        }
        for reviewer in reviewers {
            self.register_reviewer(reviewer, workspace, None, agent).await;
        }
    }

    /// Register one reviewer as a child of the run, with the parent recorded.
    pub async fn register_reviewer(
        &self,
        reviewer: &str,
        workspace: &Path,
        console_log: Option<&Path>,
        agent: AgentSoftware,
    ) {
        let record = self.reviewer_session_record(reviewer, workspace, console_log, agent);
        self.upsert(&record, &format!("{reviewer}'s child session")).await;
    }

    /// The row [`Self::register_reviewer`] writes.
    ///
    /// Separated from the write so a unit test can assert what the registrar
    /// *records* without a database, which is the only layer at which "this
    /// goes through the shared parentage helper" can be asserted on the call
    /// rather than inferred from a column.
    fn reviewer_session_record(
        &self,
        reviewer: &str,
        workspace: &Path,
        console_log: Option<&Path>,
        agent: AgentSoftware,
    ) -> SessionRecord {
        let child_id = reviewer_child_session_id(&self.run_id, reviewer);
        let mut record = SessionRecord {
            // The run's task, so a child is reachable from the same task row.
            task_id: Some(self.run_id.clone()),
            role: Some(reviewer.to_string()),
            status: STATUS_RUNNING.to_string(),
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            log_path: console_log.map(|path| path.to_string_lossy().to_string()),
            agent_config: agent_config_json(agent),
            ..blank_record(&child_id)
        };
        // The DAG edge M8 asks for, written by the SHARED helper rather than by
        // this module. Not `forked_from_session_id`: a worker is a child in the
        // fan-out, not a timeline fork of its parent, and a fork pointer
        // without a snapshot reads back as no fork at all.
        //
        // This used to be `serde_json::json!([run_id]).to_string()` right here,
        // which is a second implementation of the ledger's encoding — the drift
        // `specs/Auto-Daemonization.md` §"Implementation gap" item 3 exists to
        // prevent, and the reason `ah review`'s children and an `ah-lib`
        // workflow's children could have ended up different shapes in one
        // ledger.
        self.reviewer_parentage().record_on(&mut record);
        record
    }

    /// Who spawned a reviewer: this run.
    ///
    /// One expression of the fact, so the registrar and the test that pins it
    /// cannot disagree about it.
    #[must_use]
    pub(crate) fn reviewer_parentage(&self) -> SpawnParentage {
        SpawnParentage::of_spawner(self.run_id.clone())
    }

    /// Mark one reviewer's child session terminal.
    ///
    /// Always called for every child **before** [`Self::finish_run`], which is
    /// the ordering `specs/Task-Resource-Management.md` §6 requires of a
    /// teardown ("destroy children before parents").
    pub async fn finish_reviewer(&self, reviewer: &str, outcome: TerminalOutcome) {
        let child_id = reviewer_child_session_id(&self.run_id, reviewer);
        self.set_status(&child_id, session_status_for(outcome), true).await;
    }

    /// Mark the run's parent session terminal.
    ///
    /// `children_released` is whether every child's resources were let go. When
    /// it is false the parent is left **non-terminal** — `stopping`, with no
    /// `ended_at` — rather than marked done, because a parent marked done over
    /// an unreleased child resource is exactly how that resource becomes an
    /// orphan nothing can reach: the parent row was the only thing naming it.
    pub async fn finish_run(&self, outcome: TerminalOutcome, children_released: bool) {
        self.parent_decided.store(true, std::sync::atomic::Ordering::SeqCst);
        if children_released {
            // Children before parents, enforced HERE rather than asked of each
            // caller (`specs/Task-Resource-Management.md` §6).
            //
            // The reviewers are registered as soon as the run has an identity,
            // before the execution shape is branched on, so that no execution
            // path can omit them. That is the right place to register and it
            // puts a great deal of code between the registration and the
            // reviewer loop that finishes them: resolving the starting point,
            // validating the launch, capturing the daemon pid, building the
            // prompt package, preparing workspaces, and the detached
            // launcher's own `DiedImmediately` arm. Every one of those can
            // fail, and each failure used to arrive here with children still
            // reading `running` — whereupon this method marked the parent
            // terminal over them, which is precisely the state the ordering
            // forbids and that a reader following `session.finished` into the
            // session graph must never find.
            //
            // So the sweep is unconditional and the enforcement is structural:
            // one method writes the parent's terminal status, and it cannot do
            // so while a child of its own is non-terminal. A child that
            // already reached a real verdict keeps it — only a non-terminal
            // one is settled, as `cancelled`, which is true of a reviewer
            // whose run died before it could start.
            self.cancel_unfinished_reviewers().await;
            self.set_status(&self.run_id.clone(), session_status_for(outcome), true).await;
        } else {
            // Deliberately no sweep: the parent stays NON-terminal, so a child
            // still reading `running` violates nothing, and it is the signal
            // the reconciler needs to come back for the closure this parent
            // still names.
            self.set_status(&self.run_id.clone(), "stopping", false).await;
        }
    }

    /// Settle every registered reviewer that has not reached a terminal status.
    ///
    /// Reads each child's current status rather than tracking it in memory,
    /// because the run may have been registered by one process (the detached
    /// launcher) and finished by another (the detached child): the ledger is
    /// the only place that knows what has actually happened. `cancelled` is
    /// the honest verdict for a reviewer whose run ended before it produced
    /// one, and it is what the fan-out path already writes for a child with no
    /// outcome.
    ///
    /// Silent when a child row cannot be read: this is a best-effort registrar
    /// (see the module header), and a status that could not be fetched is not a
    /// reason to turn a finished review into a failure.
    async fn cancel_unfinished_reviewers(&self) {
        let reviewers = match self.reviewers.lock() {
            Ok(known) => known.clone(),
            Err(_) => return,
        };
        if reviewers.is_empty() {
            return;
        }
        let tenant = TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(self.db.database().pool(), &tenant);
        for reviewer in reviewers {
            let child_id = reviewer_child_session_id(&self.run_id, &reviewer);
            let Ok(Some(record)) = sessions.get(&child_id).await else {
                continue;
            };
            if TerminalOutcome::from_status(&record.status).is_some() {
                continue;
            }
            self.set_status(
                &child_id,
                session_status_for(TerminalOutcome::Cancelled),
                true,
            )
            .await;
        }
    }

    /// Whether the parent's terminal state has already been decided by
    /// [`Self::finish_run`].
    #[must_use]
    pub fn parent_is_decided(&self) -> bool {
        self.parent_decided.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record the pid of the process that owns the run, so an operator reading
    /// the session row can find the detached process the run is living in.
    pub async fn record_owner_pid(&self, pid: u32) {
        let tenant = TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(self.db.database().pool(), &tenant);
        let Ok(Some(mut record)) = sessions.get(&self.run_id).await else {
            return;
        };
        record.pid_agent = Some(i64::from(pid));
        if let Err(error) = sessions.update(&record).await {
            warn!(
                component = "ah-cli",
                operation = "review_session",
                run_id = %self.run_id,
                "could not record the detached run's owner pid: {error:#}"
            );
        }
    }

    async fn upsert(&self, record: &SessionRecord, what: &str) {
        if let Err(error) = self.db.create_session(record).await {
            Self::complain(format_args!(
                "could not register {what} ({}): {error:#}",
                record.id
            ));
        }
    }

    async fn set_status(&self, session_id: &str, status: &str, ended: bool) {
        let ended_at = ended.then(|| chrono::Utc::now().to_rfc3339());
        if let Err(error) =
            self.db.update_session_status(session_id, status, ended_at.as_deref()).await
        {
            warn!(
                component = "ah-cli",
                operation = "review_session",
                session_id,
                status,
                "could not update the session's status: {error:#}"
            );
        }
    }

    /// Say it on stderr as well as in the log.
    ///
    /// A run whose session could not be registered hands back an id that does
    /// not resolve, and a caller must learn that while it still has the command
    /// in front of it rather than from a 404 an hour later.
    fn complain(message: std::fmt::Arguments<'_>) {
        eprintln!("ah review: {message}");
        warn!(
            component = "ah-cli",
            operation = "review_session",
            "{message}"
        );
    }
}

/// The `sessions` status string for a terminal outcome.
///
/// Mirrors `TerminalOutcome::from_status`, so a status this writes is one that
/// reads back as the same outcome. `stopped` rather than `cancelled` for a
/// cancelled run would lose nothing on the round trip, but `cancelled` is the
/// honest word and the REST contract has it.
#[must_use]
pub fn session_status_for(outcome: TerminalOutcome) -> &'static str {
    match outcome {
        TerminalOutcome::Succeeded => "completed",
        TerminalOutcome::Failed => "failed",
        TerminalOutcome::Cancelled => "cancelled",
    }
}

/// The prompt the run's task row carries: substrate-authored, naming the scope
/// and the reviewers, never quoting the material under review.
fn review_task_prompt(summary: &str, reviewers: &[String]) -> String {
    let scope = summary.lines().next().unwrap_or(summary).trim();
    format!("ah review: {scope} ({} reviewers)", reviewers.len())
}

fn agent_config_json(agent: AgentSoftware) -> Option<String> {
    serde_json::to_string(&AgentChoice {
        agent: AgentSoftwareBuild {
            software: agent,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    })
    .ok()
}

/// Every field a review session does not use, so the two constructors above
/// state only what they mean.
fn blank_record(id: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: STATUS_RUNNING.to_string(),
        log_path: None,
        workspace_path: None,
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        // Detached BY CONSTRUCTION, said through the shared type rather than as
        // a bare `None`: a blank record is one nothing spawned, and the two
        // facts "no parent" and "nobody filled this in" must not be spelled the
        // same way.
        parent_session_ids: SpawnParentage::Detached.encode(),
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
    }
}

/// How long a detached launcher waits before deciding its child is alive.
///
/// Small enough that "returns promptly" stays true, long enough that a child
/// which cannot even exec — a missing binary, a bad interpreter, an immediate
/// argument refusal — has already exited by the time the launcher looks. Beyond
/// this window the child owns its own terminal state and reports it through the
/// run's report and `session.finished`.
pub const DETACHED_CHILD_GRACE: Duration = Duration::from_millis(250);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_id_names_its_run_and_its_role() {
        let id =
            reviewer_child_session_id("6f1e5b0e-0000-4000-8000-000000000001", "security-injection");
        assert_eq!(
            id,
            "6f1e5b0e-0000-4000-8000-000000000001.security-injection"
        );
        // The split point is unambiguous: a UUID run id has no dots, and the
        // reviewer name may have any number of dashes.
        let (run, reviewer) = id.split_once('.').expect("a child id is <run>.<reviewer>");
        assert_eq!(run, "6f1e5b0e-0000-4000-8000-000000000001");
        assert_eq!(reviewer, "security-injection");
    }

    #[test]
    fn a_child_id_is_a_valid_report_id() {
        // The same character class `ah session report` admits, so a child id is
        // usable everywhere the parent id is.
        let dir = std::path::Path::new("/tmp/reports");
        let id = reviewer_child_session_id("6f1e5b0e-0000-4000-8000-000000000001", "idioms");
        assert!(crate::session_report::report_path(dir, &id).is_ok());
    }

    #[test]
    fn every_terminal_outcome_round_trips_through_the_status_column() {
        for outcome in [
            TerminalOutcome::Succeeded,
            TerminalOutcome::Failed,
            TerminalOutcome::Cancelled,
        ] {
            let status = session_status_for(outcome);
            assert_eq!(
                TerminalOutcome::from_status(status),
                Some(outcome),
                "{status} must read back as {outcome}"
            );
        }
    }

    /// `ReviewRunSessions` registration calls the shared parentage helper
    /// rather than writing parent ids itself.
    ///
    /// ## Why this is asserted on the call and not only on the result
    ///
    /// A test that compared the column to the literal `["<run>"]` would pass
    /// for both implementations — the shared helper's and the hand-rolled
    /// `serde_json::json!([run_id]).to_string()` this module used to contain —
    /// and so would not notice the second one surviving. That is exactly the
    /// drift `specs/Auto-Daemonization.md` §"Implementation gap" item 3 exists
    /// to prevent: "*one* resolution helper … *shared by every launching
    /// command so their behaviour cannot drift apart*". Two implementations do
    /// not drift on the commit that adds the second one; they drift on the one
    /// after.
    ///
    /// So the expectation here is PRODUCED BY the shared helper rather than
    /// written out, and the module's own source is checked for a second
    /// encoding. The first assertion fails if the registrar writes something
    /// the helper would not; the second fails if it writes the same thing by
    /// its own means.
    ///
    /// The end-to-end half — that a review run's children and an `ah-lib`
    /// workflow's children really are one shape in the ledger — is
    /// `tests/e2e-tests/review-harness/tests/review_parentage_shape.rs`.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    async fn test_the_review_registrar_delegates_to_the_shared_spawn_path() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000002";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let runs =
            ReviewRunSessions::with_database_path(&directory.path().join("daemon.sqlite"), run_id)
                .await
                .expect("open a review run's session database");

        // The registrar's own statement of who spawned a reviewer…
        assert_eq!(
            runs.reviewer_parentage(),
            SpawnParentage::of_spawner(run_id),
            "a reviewer is spawned by its run, and that is said through the shared type"
        );

        // …and the row it writes carries exactly what that type encodes. The
        // expected value is the HELPER's output, so an encoding change moves
        // both sides together and a divergence moves only one.
        let record = runs.reviewer_session_record(
            "security-injection",
            std::path::Path::new("/tmp/review-workspace"),
            Some(std::path::Path::new("/tmp/review-workspace/console.log")),
            AgentSoftware::Claude,
        );
        assert_eq!(
            record.parent_session_ids,
            SpawnParentage::of_spawner(run_id).encode(),
            "the reviewer row's parentage must be whatever the shared helper encodes"
        );
        assert_eq!(
            record.id,
            reviewer_child_session_id(run_id, "security-injection")
        );

        // No second implementation survives in this module. Every line of the
        // non-test half that touches the column must go through the shared
        // type; the spelling that was here — `serde_json::json!([run_id])` — and
        // any other hand-rolled encoding names the column without it.
        //
        // A source check rather than a behavioural one because the behaviour of
        // a second implementation is INDISTINGUISHABLE today: it writes the same
        // bytes. What a reviewer has to be stopped from doing is adding it back,
        // and that is a property of the text.
        const SOURCE: &str = include_str!("review_session.rs");
        let body = SOURCE.split("mod tests {").next().expect("the module has a non-test half");
        let offenders: Vec<&str> = body
            .lines()
            .filter(|line| line.contains("parent_session_ids"))
            .filter(|line| !line.contains("SpawnParentage"))
            .collect();
        assert!(
            offenders.is_empty(),
            "this module encodes `parent_session_ids` without the shared helper: {offenders:?}. \
             Parentage belongs to ah_local_db::SpawnParentage so `ah review` and the ah-lib spawn \
             path cannot drift apart"
        );
    }

    /// A run that dies before its reviewers do cannot mark itself terminal
    /// over children still claiming to run.
    ///
    /// ## The ordering, and why it has to be enforced here
    ///
    /// `specs/Task-Resource-Management.md` §6 requires children to be settled
    /// before parents, and
    /// `crates/ah-notification-routing/src/fan_out_parent.rs` derives the
    /// parent's terminal state from its children for exactly that reason: "a
    /// reader that follows the event to the session graph never finds a
    /// finished parent over a child still claiming to run."
    ///
    /// Milestone M2 moved reviewer registration to the point where the run
    /// gets its identity — before the execution shape is branched on, before
    /// the detach decision, before any workspace exists — because that is the
    /// only point *every* execution path passes through. The consequence is
    /// that a great deal of fallible work now sits between registration and
    /// the loop that finishes the children: the starting point, the launch
    /// validation, the daemon pid, the prompt package, workspace preparation,
    /// and the detached launcher's `DiedImmediately` arm. Each of those
    /// reaches [`ReviewRunSessions::finish_run`] with children still
    /// `running`.
    ///
    /// So the invariant is not a property of the happy path and cannot be
    /// tested on it — `review_parentage_shape.rs` drives a run that *succeeds*
    /// and its child is terminal because the reviewer loop finished it. What
    /// is asserted here is the failure path with the same scaffolding: finish
    /// the run without finishing a single child, which is what every one of
    /// those failures does, and require that no child is left non-terminal.
    ///
    /// The second half is the opposite error: a sweep that clobbered a child
    /// which had already reported a verdict would turn a succeeded reviewer
    /// into a cancelled one, so the fan-out path's per-child outcomes must
    /// survive it.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    async fn a_run_cannot_go_terminal_over_a_reviewer_still_claiming_to_run() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000003";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let runs =
            ReviewRunSessions::with_database_path(&directory.path().join("daemon.sqlite"), run_id)
                .await
                .expect("open a review run's session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run(
            "Codebase review over all tracked files",
            &workspace,
            AgentSoftware::Claude,
            &reviewers,
        )
        .await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;

        // Read back through a SECOND connection to the same file, so what is
        // asserted is what the ledger holds rather than anything this handle
        // remembers.
        let tenant = TenantContext::default();
        let database = ah_local_db::Database::open_sqlite_path(
            &directory.path().join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("reopen the ledger");
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let read_status = |id: String| {
            let store = &store;
            async move {
                store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"))
                    .status
            }
        };

        for reviewer in &reviewers {
            let status = read_status(reviewer_child_session_id(run_id, reviewer)).await;
            assert_eq!(
                TerminalOutcome::from_status(&status),
                None,
                "a freshly registered reviewer is non-terminal, or this test proves nothing"
            );
        }

        // What every failure between registration and the reviewer loop does:
        // finish the run, having finished no child.
        runs.finish_run(TerminalOutcome::Failed, true).await;

        let parent_status = read_status(run_id.to_string()).await;
        assert_eq!(
            TerminalOutcome::from_status(&parent_status),
            Some(TerminalOutcome::Failed),
            "the run itself must still reach its terminal state: {parent_status}"
        );
        for reviewer in &reviewers {
            let status = read_status(reviewer_child_session_id(run_id, reviewer)).await;
            assert_eq!(
                TerminalOutcome::from_status(&status),
                Some(TerminalOutcome::Cancelled),
                "{reviewer}'s child session is {status} under a parent that reached \
                 {parent_status}: a terminal parent over a live child is the ordering \
                 `specs/Task-Resource-Management.md` §6 forbids"
            );
        }
    }

    /// The sweep settles only what is unsettled: a reviewer that already
    /// reported a verdict keeps it.
    ///
    /// Without this, enforcing the ordering would introduce a worse defect
    /// than the one it fixes — every reviewer of every fan-out would read
    /// `cancelled` in the ledger regardless of what it actually did, and the
    /// parent's own outcome would be derived from children whose recorded
    /// outcomes were all a lie.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    async fn settling_the_children_does_not_overwrite_a_verdict_a_reviewer_reported() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000004";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let runs = ReviewRunSessions::with_database_path(&path, run_id)
            .await
            .expect("open a review run's session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run("review", &workspace, AgentSoftware::Claude, &reviewers).await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;

        // One reviewer finished for real, the way the reviewer loop and the
        // fan-out path both finish one.
        runs.finish_reviewer("security", TerminalOutcome::Succeeded).await;
        runs.finish_run(TerminalOutcome::Failed, true).await;

        let tenant = TenantContext::default();
        let database =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the ledger");
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let status_of = |id: String| {
            let store = &store;
            async move {
                store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"))
                    .status
            }
        };
        assert_eq!(
            TerminalOutcome::from_status(
                &status_of(reviewer_child_session_id(run_id, "security")).await
            ),
            Some(TerminalOutcome::Succeeded),
            "a reviewer that succeeded must not be rewritten as cancelled by the sweep"
        );
        assert_eq!(
            TerminalOutcome::from_status(
                &status_of(reviewer_child_session_id(run_id, "idioms")).await
            ),
            Some(TerminalOutcome::Cancelled),
            "the reviewer that never reported is the one the sweep settles"
        );
    }

    #[test]
    fn the_task_prompt_states_the_scope_without_quoting_the_material() {
        let prompt = review_task_prompt(
            "Codebase review over all tracked files\nTracked files: 4212",
            &["security".to_string(), "idioms".to_string()],
        );
        assert_eq!(
            prompt,
            "ah review: Codebase review over all tracked files (2 reviewers)"
        );
    }
}
