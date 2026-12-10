// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's half of "the daemon is the only writer of `daemon.sqlite`" for
//! the session registry (RA-M1b S2,
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`).
//!
//! A wrapper sends a [`SessionWriteRequest`] (`crate::session_write`) over the
//! control socket; this module performs it with the same [`RunSessions`] code
//! the wrapper runs when it writes the file itself, on the daemon's pool. The
//! daemon:
//!
//! - checks the request names **its** database, so a test's file or a
//!   supervisor's other one is written by the process that holds it, not by a
//!   daemon that does not own it;
//! - keeps one [`RunSessions`] per run for the run's life, because the run's
//!   state is part of the rules: the children a parent must not end over, the
//!   Git baselines still being captured, the suspension after a lock timeout.
//!   The wrapper sends its child set with every request, so a daemon that
//!   restarted mid-run rebuilds it, and forgets a run once it has ended and
//!   no baseline is pending (or after [`IDLE_RUN`] without a request);
//! - opens its pool lazily, on the first request that needs it, so a daemon
//!   nobody registers a run through holds no extra descriptors
//!   (`daemon::nofile`), and shares that one pool across every run.
//!
//! It tolerates a pinned wrapper that still writes the file directly: that
//! wrapper's writes and this module's are ordinary SQLite writers of one WAL
//! file, serialised by SQLite's lock with the busy handler both pools carry.
//!
//! **On a hub whose state is in PostgreSQL** (FHA-M4,
//! `specs/Auto-Daemonization.md` § "Work that runs once per host"), the
//! writer is [`DaemonSessionWriter::for_hub`]: every write, the registry's,
//! the limit observations and the proxy's ledger, is performed on the hub's
//! database, where the REST server keeps the same tables, and `daemon.sqlite`
//! is never opened. There a decline a writer would take as "write it
//! yourself" (another database, another protocol version, a request it
//! cannot decode) is answered as a failure, logged at warn, so no writer
//! falls back to the file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_core::db::DatabaseManager;
use tokio::sync::{OnceCell, RwLock};
use tracing::{debug, warn};

use crate::run_sessions::{LaunchRunDescriptor, RunSessions};
use crate::session_write::{
    LaunchWire, SESSION_WRITE_PROTOCOL_VERSION, SessionOp, SessionWriteReply, SessionWriteRequest,
};

/// How long a run's state is kept with no request for it. A wrapper that is
/// killed cannot end its run, so its entry would otherwise stay for the life
/// of the daemon. An hour is longer than any pause inside a run, and a run
/// that outlives it is rebuilt by its next request.
const IDLE_RUN: Duration = Duration::from_secs(60 * 60);

/// One run's state in the daemon.
struct Entry {
    runs: Arc<RwLock<RunSessions>>,
    /// The launch baseline wait this copy was last told.
    applied_wait_ms: Option<u64>,
    last_used: Instant,
}

/// Performs wrappers' session-registry writes on the daemon's database.
pub struct DaemonSessionWriter {
    /// The daemon's database, absolute.
    database: PathBuf,
    /// The one pool every run's copy writes on, opened on first use.
    manager: OnceCell<DatabaseManager>,
    runs: tokio::sync::Mutex<HashMap<String, Entry>>,
    /// The daemon of a hub whose state is in PostgreSQL ([`Self::for_hub`]):
    /// its declines are failures.
    hub: bool,
}

impl std::fmt::Debug for DaemonSessionWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonSessionWriter")
            .field("database", &self.database)
            .field("hub", &self.hub)
            .finish_non_exhaustive()
    }
}

impl DaemonSessionWriter {
    /// A writer for the daemon whose database is `database`.
    #[must_use]
    pub fn new(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            manager: OnceCell::new(),
            runs: tokio::sync::Mutex::new(HashMap::new()),
            hub: false,
        })
    }

    /// The writer of a hub whose state is in PostgreSQL: it performs every
    /// write on `hub`, the database the REST server opened, and never opens
    /// the file at `database`, which wrappers still name in their requests.
    #[must_use]
    pub fn for_hub(database: &Path, hub: ah_local_db::Database) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            manager: OnceCell::new_with(Some(DatabaseManager::with_database(hub))),
            runs: tokio::sync::Mutex::new(HashMap::new()),
            hub: true,
        })
    }

    /// The writer of a hub whose daemon runs without its REST server, so
    /// without the hub's database: every write that needs it fails, and the
    /// file is never opened in its place.
    #[must_use]
    pub fn for_hub_without_database(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            manager: OnceCell::new(),
            runs: tokio::sync::Mutex::new(HashMap::new()),
            hub: true,
        })
    }

    /// A decline: on a hub a failure, logged, so the writer does not write
    /// the file; elsewhere "write it yourself".
    fn declined(&self, what: &str, message: String) -> Result<String, String> {
        if self.hub {
            warn!(
                component = "ah-cli",
                operation = "session_writer",
                "declined a {what} on a hub whose state is in PostgreSQL; answering it as a \
                 failure so the writer does not write daemon.sqlite: {message}"
            );
            Err(format!(
                "this hub keeps its state in PostgreSQL and its daemon declined the {what}: \
                 {message}"
            ))
        } else {
            Ok(message)
        }
    }

    /// The closure the control socket carries: JSON request in, JSON
    /// [`SessionWriteReply`] out. Every failure is a reply, so the `Err` side
    /// (a daemon that cannot answer at all) is never used.
    #[must_use]
    pub fn into_control_writer(self: Arc<Self>) -> ah_server::rpc::server::SessionWriter {
        Arc::new(move |payload: Vec<u8>| {
            let writer = self.clone();
            Box::pin(async move {
                // The proxy's session account ledger sends its writes through
                // the same request (RA-M1b S3b); its payload carries a
                // `ledger_version` field no registry request has.
                if crate::limit_write::is_limit_write_payload(&payload) {
                    let reply = writer.perform_limit_write(&payload).await;
                    return serde_json::to_vec(&reply)
                        .map_err(|error| format!("encode the limit write reply: {error}"));
                }
                if llm_api_proxy::session_ledger_wire::is_ledger_payload(&payload) {
                    let reply = writer.perform_ledger(&payload).await;
                    return serde_json::to_vec(&reply)
                        .map_err(|error| format!("encode the ledger write reply: {error}"));
                }
                let reply = writer.perform(&payload).await;
                serde_json::to_vec(&reply)
                    .map_err(|error| format!("encode the session write reply: {error}"))
            })
        })
    }

    /// Perform the limit-observation write `payload` carries
    /// ([`crate::limit_write`], RA-M1b S4c): an `ah credentials` command's
    /// probe results, recorded through the daemon's own notifying store.
    pub async fn perform_limit_write(&self, payload: &[u8]) -> crate::limit_write::LimitWriteReply {
        use crate::limit_write::{
            LIMIT_WRITE_PROTOCOL_VERSION, LimitWriteReply, LimitWriteRequest, perform,
        };
        let unsupported = |message: String| match self.declined("limit write", message) {
            Ok(message) => LimitWriteReply::Unsupported { message },
            Err(message) => LimitWriteReply::Failed { message },
        };
        let request: LimitWriteRequest = match serde_json::from_slice(payload) {
            Ok(request) => request,
            Err(error) => {
                return unsupported(format!(
                    "this daemon cannot decode the limit write: {error}"
                ));
            }
        };
        if request.limit_write_version != LIMIT_WRITE_PROTOCOL_VERSION {
            return unsupported(format!(
                "this daemon speaks limit-write protocol {LIMIT_WRITE_PROTOCOL_VERSION}, the \
                 request is version {}",
                request.limit_write_version
            ));
        }
        if !same_file(&request.database, &self.database) {
            return unsupported(format!(
                "this daemon owns {}, not {}",
                self.database.display(),
                request.database.display()
            ));
        }
        let manager = match self.manager().await {
            Ok(manager) => manager,
            Err(message) => return unsupported(message),
        };
        perform(&request, manager.database()).await
    }

    /// Perform the proxy ledger write `payload` carries
    /// ([`llm_api_proxy::session_ledger_wire`]).
    pub async fn perform_ledger(
        &self,
        payload: &[u8],
    ) -> llm_api_proxy::session_ledger_wire::LedgerReply {
        use llm_api_proxy::session_ledger_wire::{
            LEDGER_PROTOCOL_VERSION, LedgerReply, LedgerRequest, perform,
        };
        let unsupported = |message: String| match self.declined("ledger write", message) {
            Ok(message) => LedgerReply::Unsupported(message),
            Err(message) => LedgerReply::Failed { message },
        };
        let request: LedgerRequest = match serde_json::from_slice(payload) {
            Ok(request) => request,
            Err(error) => {
                return unsupported(format!(
                    "this daemon cannot decode the ledger write: {error}"
                ));
            }
        };
        if request.ledger_version != LEDGER_PROTOCOL_VERSION {
            return unsupported(format!(
                "this daemon speaks ledger protocol {LEDGER_PROTOCOL_VERSION}, the request is \
                 version {}",
                request.ledger_version
            ));
        }
        if !same_file(&request.database, &self.database) {
            return unsupported(format!(
                "this daemon owns {}, not {}",
                self.database.display(),
                request.database.display()
            ));
        }
        if matches!(
            request.op,
            llm_api_proxy::session_ledger_wire::LedgerOp::Hello
        ) {
            return LedgerReply::Done;
        }
        let manager = match self.manager().await {
            Ok(manager) => manager,
            Err(message) => return unsupported(message),
        };
        perform(&request, manager.database()).await
    }

    /// Perform the write `payload` carries.
    pub async fn perform(&self, payload: &[u8]) -> SessionWriteReply {
        let (request, manager) = match self.admit(payload).await {
            Ok(admitted) => admitted,
            Err(reply) => return reply,
        };
        // A registry operation is the session's, not a run's: it is performed
        // on the store directly, with no run state.
        if let SessionOp::Registry(op) = &request.op {
            return execute_registry(manager.database(), op.clone()).await;
        }
        let ends_run = request.op.ends_run();
        let run_id = request.run_id.clone();
        let entry = self.entry_for(&manager, &request).await;
        let reply = {
            let runs = entry.read().await;
            runs.remember_reviewers(&request.reviewers);
            execute(&runs, request.op).await
        };
        if ends_run {
            self.forget_if_finished(&run_id).await;
        }
        reply
    }

    /// Decode and gate one request: its version, the database it names, and
    /// a `Hello` (answered here). `Err` is the answer.
    async fn admit(
        &self,
        payload: &[u8],
    ) -> Result<(SessionWriteRequest, DatabaseManager), SessionWriteReply> {
        let unsupported = |message: String| match self.declined("session write", message) {
            Ok(message) => SessionWriteReply::Unsupported { message },
            Err(message) => SessionWriteReply::Failed { message },
        };
        let request: SessionWriteRequest = serde_json::from_slice(payload).map_err(|error| {
            unsupported(format!(
                "this daemon cannot decode the session write: {error}"
            ))
        })?;
        if request.version != SESSION_WRITE_PROTOCOL_VERSION {
            return Err(unsupported(format!(
                "this daemon speaks session-write protocol {SESSION_WRITE_PROTOCOL_VERSION}, the \
                 request is version {}",
                request.version
            )));
        }
        if !same_file(&request.database, &self.database) {
            return Err(unsupported(format!(
                "this daemon owns {}, not {}",
                self.database.display(),
                request.database.display()
            )));
        }
        if matches!(request.op, SessionOp::Hello) {
            return Err(SessionWriteReply::Done);
        }
        let manager = self.manager().await.map_err(unsupported)?;
        Ok((request, manager))
    }

    /// [`Self::perform`] for a `Hello` and the registry operations only (a
    /// test's in-process route: `crate::session_write::SessionWriteRoute::in_process`).
    /// Kept apart from the run operations, whose handles route back through
    /// the session-write route.
    #[cfg(test)]
    pub(crate) async fn perform_registry(&self, payload: &[u8]) -> SessionWriteReply {
        let (request, manager) = match self.admit(payload).await {
            Ok(admitted) => admitted,
            Err(reply) => return reply,
        };
        match request.op {
            SessionOp::Registry(op) => execute_registry(manager.database(), op).await,
            other => SessionWriteReply::Unsupported {
                message: format!("the in-process route serves registry operations, not {other:?}"),
            },
        }
    }

    /// The daemon's pool, opened on first use.
    async fn manager(&self) -> Result<DatabaseManager, String> {
        // A hub's writer has its database from the start, or none: it never
        // opens the file.
        if self.hub {
            return self.manager.get().cloned().ok_or_else(|| {
                "this hub's daemon runs without its REST server, so it holds no database to \
                 write on"
                    .to_string()
            });
        }
        self.manager
            .get_or_try_init(|| async {
                let url = format!("sqlite:{}", self.database.display());
                DatabaseManager::with_path_and_migration_lock_wait(
                    &url,
                    ah_local_db::MigrationLockWait::AtMost(
                        crate::run_sessions::launch_database_lock_wait(),
                    ),
                )
                .await
                .map_err(|error| {
                    format!(
                        "the daemon could not open its session database {}: {error:#}",
                        self.database.display()
                    )
                })
            })
            .await
            .cloned()
    }

    /// The run's copy, created on its first request, with the baseline wait
    /// the wrapper last said applied.
    async fn entry_for(
        &self,
        manager: &DatabaseManager,
        request: &SessionWriteRequest,
    ) -> Arc<RwLock<RunSessions>> {
        let now = Instant::now();
        let (runs, needs_wait) = {
            let mut table = self.runs.lock().await;
            // Forget what nothing has asked for in a long time, and holds no
            // baseline: a wrapper that was killed never ends its run.
            table.retain(|run, entry| {
                let idle = now.duration_since(entry.last_used) > IDLE_RUN;
                let finished_baseline = entry
                    .runs
                    .try_read()
                    .map(|runs| !runs.has_pending_baselines())
                    .unwrap_or(false);
                let keep = !(idle && finished_baseline);
                if !keep {
                    debug!(
                        component = "ah-cli",
                        operation = "session_writer",
                        run_id = %run,
                        "forgetting an idle run"
                    );
                }
                keep
            });
            let entry = table.entry(request.run_id.clone()).or_insert_with(|| Entry {
                runs: Arc::new(RwLock::new(RunSessions::from_manager(
                    manager.clone(),
                    &self.database,
                    &request.run_id,
                ))),
                applied_wait_ms: None,
                last_used: now,
            });
            entry.last_used = now;
            let needs_wait = request
                .launch_baseline_wait_ms
                .filter(|wanted| entry.applied_wait_ms != Some(*wanted));
            if let Some(wanted) = needs_wait {
                entry.applied_wait_ms = Some(wanted);
            }
            (entry.runs.clone(), needs_wait)
        };
        if let Some(millis) = needs_wait {
            runs.write()
                .await
                .wait_for_launch_baselines_at_most(Duration::from_millis(millis));
        }
        runs
    }

    /// Drop the run's copy once it has ended, unless a Git baseline of one of
    /// its sessions is still being captured (the session's end finishes it).
    async fn forget_if_finished(&self, run_id: &str) {
        let mut table = self.runs.lock().await;
        let finished = match table.get(run_id) {
            Some(entry) => {
                entry.runs.try_read().map(|runs| !runs.has_pending_baselines()).unwrap_or(false)
            }
            None => false,
        };
        if finished {
            table.remove(run_id);
        }
    }

    /// How many runs the daemon holds state for, for the tests.
    #[cfg(test)]
    pub(crate) async fn runs_held(&self) -> usize {
        self.runs.lock().await.len()
    }
}

/// Perform one session-registry operation ([`crate::session_write::RegistryOp`])
/// on `db`'s store and describe the outcome: the daemon's for a request it was
/// sent (the hub's database on a PostgreSQL hub), and the file's for a
/// launcher on a SQLite host, so both run the same code
/// (`specs/Auto-Daemonization.md` § "Work that runs once per host").
pub(crate) async fn execute_registry(
    db: &ah_local_db::Database,
    op: crate::session_write::RegistryOp,
) -> SessionWriteReply {
    use crate::session_write::RegistryOp;
    use ah_local_db::{SessionEventStore, SessionStore, TenantContext};
    let tenant = TenantContext::default();
    let store = SessionStore::for_database(db, &tenant);
    let value: anyhow::Result<serde_json::Value> = async {
        Ok(match op {
            RegistryOp::Get { session_id } => serde_json::to_value(store.get(&session_id).await?)?,
            RegistryOp::AccountAffinity { session_id } => {
                serde_json::to_value(store.account_affinity(&session_id).await?)?
            }
            RegistryOp::LiveAccountSessionCounts => {
                serde_json::to_value(store.live_account_session_counts().await?)?
            }
            RegistryOp::LatestLimitWindows => {
                let rows = ah_local_db::AccountLimitStore::new(db.pool())
                    .latest_windows(ah_local_db::DEFAULT_TENANT_ID, None)
                    .await?;
                serde_json::to_value(rows.into_iter().map(|row| row.values).collect::<Vec<_>>())?
            }
            RegistryOp::ResumeAccountAffinity {
                session_id,
                candidates,
                choice,
                at_ms,
            } => {
                let events = SessionEventStore::new(db.pool());
                let binding = ah_local_db::resume_session_account_affinity(
                    &store,
                    &events,
                    ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
                    &session_id,
                    &candidates,
                    |_permitted: &[ah_local_db::ResumeAccountCandidate]| choice,
                    at_ms,
                )
                .await?;
                serde_json::to_value(binding)?
            }
            RegistryOp::MarkResumedLive { session_id } => serde_json::to_value(
                ah_local_db::mark_resumed_session_live(&store, &session_id).await?,
            )?,
            RegistryOp::RecordAccountAffinity {
                session_id,
                affinity,
            } => {
                serde_json::to_value(store.record_account_affinity(&session_id, &affinity).await?)?
            }
            RegistryOp::RecordWorkspaceFacts { session_id, facts } => {
                serde_json::to_value(store.record_workspace_facts(&session_id, &facts).await?)?
            }
            RegistryOp::CostLineage {
                session_id,
                native_ids,
                resumed,
            } => serde_json::to_value(
                ah_tui::lineage::resolve_lineage(
                    db.pool(),
                    &session_id,
                    &native_ids.into_iter().collect(),
                    resumed,
                )
                .await?,
            )?,
            RegistryOp::RecordSpawnParentage {
                session_id,
                recorded_parents,
                recipient,
                workspace_path,
            } => serde_json::to_value(
                crate::sub_session_reporting::record_parentage(
                    db,
                    session_id.as_deref(),
                    recorded_parents,
                    recipient,
                    workspace_path,
                )
                .await?,
            )?,
            RegistryOp::StartingPointInUse { starting_point_id } => {
                serde_json::to_value(store.starting_point_in_use(&starting_point_id).await?)?
            }
            RegistryOp::StartingPointArtifactInUse { artifact_identity } => serde_json::to_value(
                store.starting_point_artifact_in_use(&artifact_identity).await?,
            )?,
            RegistryOp::RecordAccountNotice {
                session_id,
                payload,
            } => {
                SessionEventStore::new(db.pool())
                    .append(&session_id, "log", Some(&payload))
                    .await?;
                serde_json::Value::Null
            }
        })
    }
    .await;
    match value {
        Ok(value) => SessionWriteReply::Registry { value },
        Err(error) => {
            match error
                .chain()
                .find_map(|cause| match cause.downcast_ref::<ah_local_db::Error>() {
                    Some(ah_local_db::Error::DataSourcePolicy(refusal)) => Some(refusal.clone()),
                    _ => None,
                }) {
                Some(refusal) => SessionWriteReply::DataSourcePolicyRefused { refusal },
                None => SessionWriteReply::Failed {
                    message: format!("{error:#}"),
                },
            }
        }
    }
}

/// Run one operation on the run's copy and describe the outcome.
async fn execute(runs: &RunSessions, op: SessionOp) -> SessionWriteReply {
    match op {
        SessionOp::Hello => SessionWriteReply::Done,
        SessionOp::RegisterRun {
            summary,
            repo_root,
            agent,
            reviewers,
        } => {
            runs.register_run(&summary, &repo_root, agent, &reviewers).await;
            SessionWriteReply::Done
        }
        SessionOp::TryRegisterLaunch { descriptor } => {
            let borrowed = descriptor_of(&descriptor);
            result_reply(runs.try_register_launch(&borrowed).await)
        }
        SessionOp::TryRegisterLaunchInCatalogWorkspace { descriptor } => {
            let borrowed = descriptor_of(&descriptor);
            result_reply(runs.try_register_launch_in_catalog_workspace(&borrowed).await)
        }
        SessionOp::RecordCatalogWorkspace { workspace_path } => {
            result_reply(runs.record_catalog_workspace(&workspace_path).await)
        }
        SessionOp::RegisterReviewers {
            reviewers,
            workspace,
            agent,
        } => {
            runs.register_reviewers(&reviewers, &workspace, agent).await;
            SessionWriteReply::Done
        }
        SessionOp::RegisterReviewer {
            reviewer,
            workspace,
            console_log,
            agent,
        } => {
            runs.register_reviewer(&reviewer, &workspace, console_log.as_deref(), agent)
                .await;
            SessionWriteReply::Done
        }
        SessionOp::SetReviewerState { reviewer, state } => {
            runs.set_reviewer_state(&reviewer, state.into()).await;
            SessionWriteReply::Done
        }
        SessionOp::FinishReviewer { reviewer, outcome } => {
            runs.finish_reviewer(&reviewer, outcome.into()).await;
            SessionWriteReply::Done
        }
        SessionOp::ReviewerWorkEnded { reviewer } => {
            runs.reviewer_work_ended(&reviewer).await;
            SessionWriteReply::Done
        }
        SessionOp::FinishRun {
            outcome,
            children_released,
            pending_phases,
        } => {
            let phases: Vec<&str> = pending_phases.iter().map(String::as_str).collect();
            runs.finish_run_with_phases(outcome.into(), children_released, &phases).await;
            SessionWriteReply::Done
        }
        SessionOp::EndRunDormant { end } => {
            runs.end_run_dormant(end).await;
            SessionWriteReply::Done
        }
        SessionOp::SpawnedBy => SessionWriteReply::Strings {
            values: runs.spawned_by().await,
        },
        SessionOp::RunStatus => SessionWriteReply::Status {
            value: runs.run_status().await,
        },
        SessionOp::RunPriority => match runs.run_priority().await {
            Ok(value) => SessionWriteReply::Priority { value, error: None },
            Err(error) => SessionWriteReply::Priority {
                value: None,
                error: Some(format!("{error:#}")),
            },
        },
        SessionOp::RecordOwnerPid { pid } => {
            runs.record_owner_pid(pid).await;
            SessionWriteReply::Done
        }
        SessionOp::RecordWorkspace(record) => {
            runs.record_workspace(&record).await;
            SessionWriteReply::Done
        }
        SessionOp::RecordSandboxSpec { spec, digest } => {
            runs.record_sandbox_spec_text(&spec, &digest).await;
            SessionWriteReply::Done
        }
        SessionOp::RecordSeed { seed, affinity } => {
            runs.record_seed(&seed, affinity).await;
            SessionWriteReply::Done
        }
        SessionOp::RefuseAHeldName { requested } => {
            result_reply(runs.refuse_a_held_name_for_launch(&requested).await)
        }
        SessionOp::FinishLaunchBaseline { session_id } => {
            runs.finish_launch_baseline(&session_id).await;
            SessionWriteReply::Done
        }
        SessionOp::ReconcileParentTask { session_id } => {
            runs.reconcile_parent_task(&session_id).await;
            SessionWriteReply::Done
        }
        // `perform` answers these on the store itself, with no run state.
        SessionOp::Registry(_) => SessionWriteReply::Failed {
            message: "a registry operation is not a run's".to_string(),
        },
    }
}

/// The borrowed descriptor `wire` describes.
fn descriptor_of(wire: &LaunchWire) -> LaunchRunDescriptor<'_> {
    LaunchRunDescriptor {
        unit: &wire.unit,
        role: &wire.role,
        worker_noun: &wire.worker_noun,
        prompt: wire.prompt.clone(),
        workspace_path: &wire.workspace_path,
        workspace_provider: wire.workspace_provider.as_deref(),
        continuous_snapshots: wire.continuous_snapshots,
        agent: wire.agent,
        workers: &wire.workers,
        priority: wire.priority,
        origin_front_end: wire.origin_front_end.clone(),
        description: wire.description.as_deref(),
        name: wire.name.as_ref(),
        manager: wire.manager.as_ref(),
    }
}

/// The reply for an operation that returns an `anyhow::Result<()>`: a held
/// name keeps its shape, which the launcher reports to the operator.
fn result_reply(result: anyhow::Result<()>) -> SessionWriteReply {
    match result {
        Ok(()) => SessionWriteReply::Done,
        Err(error) => match error.downcast_ref::<ah_local_db::Error>() {
            Some(ah_local_db::Error::SessionNameHeld {
                name,
                holder_session_id,
            }) => SessionWriteReply::NameHeld {
                name: name.clone(),
                holder_session_id: holder_session_id.clone(),
            },
            _ => {
                warn!(
                    component = "ah-cli",
                    operation = "session_writer",
                    "a session write failed: {error:#}"
                );
                SessionWriteReply::Failed {
                    message: format!("{error:#}"),
                }
            }
        },
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::AgentSoftware;

    fn request(database: &Path, run_id: &str, op: SessionOp) -> Vec<u8> {
        serde_json::to_vec(&SessionWriteRequest {
            version: SESSION_WRITE_PROTOCOL_VERSION,
            database: database.to_path_buf(),
            run_id: run_id.to_string(),
            reviewers: Vec::new(),
            launch_baseline_wait_ms: None,
            op,
        })
        .expect("encode a request")
    }

    /// FHA-M4: on a hub whose state is in PostgreSQL, the registry's writes,
    /// a command's limit observations and the proxy's ledger are performed on
    /// the hub's database, and no kind of write makes `daemon.sqlite`: the
    /// file is checked after each (`specs/Auto-Daemonization.md` § "Work that
    /// runs once per host"). A fresh writer over the same database reads the
    /// run's end back, so it was not held in the first writer's memory.
    /// Real PostgreSQL (`DATABASE_URL`, the cluster
    /// `scripts/with-ephemeral-postgres.sh` starts).
    #[tokio::test]
    async fn on_a_postgres_hub_every_write_lands_in_postgres_and_no_file_is_made() {
        use crate::limit_write::{
            LIMIT_WRITE_PROTOCOL_VERSION, LimitWriteReply, LimitWriteRequest,
        };
        use llm_api_proxy::session_ledger_wire::{
            LEDGER_PROTOCOL_VERSION, LedgerOp, LedgerReply, LedgerRequest,
        };
        let url = crate::daemon::queue_writer::test_support::postgres_hub_with_session(
            "ses_unrelated",
            "running",
        )
        .await;
        let open_hub = || async {
            ah_local_db::Database::open_single_owner_postgres(
                &url,
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("the hub's database")
        };
        let hub = open_hub().await;
        let dir = tempfile::tempdir().expect("state directory");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::for_hub(&database, hub.clone());
        let no_file = |after: &str| {
            assert!(!database.exists(), "{after} made {}", database.display());
            assert_eq!(
                std::fs::read_dir(dir.path()).expect("list").count(),
                0,
                "{after} wrote into the state directory"
            );
        };

        // The registry.
        let registered = writer
            .perform(&request(
                &database,
                "run-pg",
                SessionOp::RegisterRun {
                    summary: "hub writer test".to_string(),
                    repo_root: dir.path().to_path_buf(),
                    agent: AgentSoftware::Acp,
                    reviewers: Vec::new(),
                },
            ))
            .await;
        assert_eq!(registered, SessionWriteReply::Done);
        no_file("a registry write");

        // A command's limit observations.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let windows = ah_account_limits::parse_limit_headers(
            ah_account_limits::LimitProvider::AnthropicApi,
            [
                ("anthropic-ratelimit-requests-limit", "100"),
                ("anthropic-ratelimit-requests-remaining", "42"),
            ],
            now_ms,
        );
        let account = ah_credentials::Account::new(
            "work-hub".to_string(),
            ah_domain_types::AgentSoftware::Claude,
        );
        let limit = serde_json::to_vec(&LimitWriteRequest {
            limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
            database: database.clone(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            observations: ah_credentials::account_limits::probe_observations(
                &account, &windows, "d", now_ms,
            ),
        })
        .expect("encode");
        assert_eq!(
            writer.perform_limit_write(&limit).await,
            LimitWriteReply::Done
        );
        no_file("a limit write");
        let rows = ah_local_db::AccountLimitStore::for_database(&hub)
            .latest_windows(ah_local_db::DEFAULT_TENANT_ID, None)
            .await
            .expect("read the windows from PostgreSQL");
        assert!(!rows.is_empty(), "the observations are in PostgreSQL");

        // The proxy's ledger, on the run's session.
        let ledger = serde_json::to_vec(&LedgerRequest {
            ledger_version: LEDGER_PROTOCOL_VERSION,
            database: database.clone(),
            session_id: "run-pg".to_string(),
            org_id: None,
            op: LedgerOp::GoverningDataSources,
        })
        .expect("encode");
        assert_eq!(
            writer.perform_ledger(&ledger).await,
            LedgerReply::Sources(Vec::new())
        );
        no_file("a ledger write");

        // The run's end, read back by another writer over the same database.
        let ended = writer
            .perform(&request(
                &database,
                "run-pg",
                SessionOp::EndRunDormant {
                    end: crate::run_sessions::DormantEnd::Stopped,
                },
            ))
            .await;
        assert_eq!(ended, SessionWriteReply::Done);
        let fresh = DaemonSessionWriter::for_hub(&database, open_hub().await);
        assert_eq!(
            fresh.perform(&request(&database, "run-pg", SessionOp::RunStatus)).await,
            SessionWriteReply::Status {
                value: Some("stopped".to_string())
            },
            "the run's end is in PostgreSQL"
        );
        no_file("the whole flow, reads included");
    }

    /// FHA-M4: on a hub, every decline a writer would take as "write it
    /// yourself" is a failure, for each kind of write, so no writer falls back
    /// to `daemon.sqlite`. The hub's database is irrelevant to the mapping; a
    /// SQLite one stands in for it.
    #[tokio::test]
    async fn on_a_postgres_hub_a_decline_is_a_failure() {
        use crate::limit_write::{
            LIMIT_WRITE_PROTOCOL_VERSION, LimitWriteReply, LimitWriteRequest,
        };
        use llm_api_proxy::session_ledger_wire::{
            LEDGER_PROTOCOL_VERSION, LedgerOp, LedgerReply, LedgerRequest,
        };
        let dir = tempfile::tempdir().expect("temp dir");
        let stand_in = ah_local_db::Database::open_sqlite_path(
            &dir.path().join("hub-stand-in.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("a database");
        let database = dir.path().join("daemon.sqlite");
        let other = dir.path().join("other.sqlite");
        let writer = DaemonSessionWriter::for_hub(&database, stand_in);

        // The registry: another database, another version, not a request.
        for payload in [
            request(&other, "run-x", SessionOp::RunStatus),
            serde_json::to_vec(&SessionWriteRequest {
                version: SESSION_WRITE_PROTOCOL_VERSION + 1,
                ..serde_json::from_slice(&request(&database, "run-x", SessionOp::RunStatus))
                    .expect("decode")
            })
            .expect("encode"),
            b"not a request".to_vec(),
        ] {
            let reply = writer.perform(&payload).await;
            assert!(
                matches!(reply, SessionWriteReply::Failed { .. }),
                "{reply:?}"
            );
        }
        // A limit write and a ledger write naming another database.
        let limit = serde_json::to_vec(&LimitWriteRequest {
            limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
            database: other.clone(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            observations: Vec::new(),
        })
        .expect("encode");
        let reply = writer.perform_limit_write(&limit).await;
        assert!(matches!(reply, LimitWriteReply::Failed { .. }), "{reply:?}");
        for (target, version) in [
            (&other, LEDGER_PROTOCOL_VERSION),
            (&database, LEDGER_PROTOCOL_VERSION + 1),
        ] {
            let ledger = serde_json::to_vec(&LedgerRequest {
                ledger_version: version,
                database: target.clone(),
                session_id: "run-x".to_string(),
                org_id: None,
                op: LedgerOp::Hello,
            })
            .expect("encode");
            let reply = writer.perform_ledger(&ledger).await;
            assert!(matches!(reply, LedgerReply::Failed { .. }), "{reply:?}");
        }
        assert!(!database.exists(), "no decline made the file");
    }

    /// FHA-M4: a hub daemon running without its REST server holds no
    /// database; it fails a write that needs one and still never opens the
    /// file in its place.
    #[tokio::test]
    async fn a_hub_daemon_without_its_database_fails_writes_and_makes_no_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::for_hub_without_database(&database);
        assert_eq!(
            writer.perform(&request(&database, "run-y", SessionOp::Hello)).await,
            SessionWriteReply::Done,
            "the probe needs no database"
        );
        let reply = writer.perform(&request(&database, "run-y", SessionOp::RunStatus)).await;
        assert!(
            matches!(reply, SessionWriteReply::Failed { .. }),
            "{reply:?}"
        );
        assert!(!database.exists());
    }

    /// A wrapper asks first whether the daemon performs session writes; the
    /// answer must not cost the daemon its database.
    /// RA-M1b S4c: a command's limit observations are recorded on the daemon's
    /// pool, and another database is declined.
    #[tokio::test]
    async fn a_limit_write_is_recorded_and_a_foreign_one_is_declined() {
        use crate::limit_write::{
            LIMIT_WRITE_PROTOCOL_VERSION, LimitWriteReply, LimitWriteRequest,
        };
        let directory = tempfile::tempdir().expect("a temp dir");
        let path = directory.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&path);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let windows = ah_account_limits::parse_limit_headers(
            ah_account_limits::LimitProvider::AnthropicApi,
            [
                ("anthropic-ratelimit-requests-limit", "100"),
                ("anthropic-ratelimit-requests-remaining", "42"),
            ],
            now_ms,
        );
        let account = ah_credentials::Account::new(
            "work-s4c-daemon".to_string(),
            ah_domain_types::AgentSoftware::Claude,
        );
        let observations =
            ah_credentials::account_limits::probe_observations(&account, &windows, "d", now_ms);
        let bytes = |database: &Path| {
            serde_json::to_vec(&LimitWriteRequest {
                limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
                database: database.to_path_buf(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                observations: observations.clone(),
            })
            .expect("encode")
        };
        assert_eq!(
            writer.perform_limit_write(&bytes(&path)).await,
            LimitWriteReply::Done
        );
        let pool = ah_local_db::connection::open_sqlite_read_only(&path).await.expect("read-only");
        let rows = ah_local_db::AccountLimitStore::new(&pool)
            .latest_windows(ah_local_db::DEFAULT_TENANT_ID, None)
            .await
            .expect("read the windows");
        assert!(!rows.is_empty(), "the daemon recorded the observations");
        assert!(matches!(
            writer.perform_limit_write(&bytes(&directory.path().join("other.sqlite"))).await,
            LimitWriteReply::Unsupported { .. }
        ));
    }

    /// RA-M1b S3b: the proxy's ledger write reaches the daemon through the same
    /// request, and the daemon answers it on its own pool; another database or
    /// protocol version is declined (the proxy then writes the file itself).
    #[tokio::test]
    async fn a_ledger_write_is_performed_and_a_foreign_one_is_declined() {
        use llm_api_proxy::session_ledger_wire::{
            LEDGER_PROTOCOL_VERSION, LedgerOp, LedgerReply, LedgerRequest,
        };
        let directory = tempfile::tempdir().expect("a temp dir");
        let path = directory.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&path);
        let bytes = |database: &Path, version: u32, op: LedgerOp| {
            serde_json::to_vec(&LedgerRequest {
                ledger_version: version,
                database: database.to_path_buf(),
                session_id: "session-proxy-ledger".to_string(),
                org_id: None,
                op,
            })
            .expect("encode")
        };
        assert_eq!(
            writer
                .perform_ledger(&bytes(&path, LEDGER_PROTOCOL_VERSION, LedgerOp::Hello))
                .await,
            LedgerReply::Done
        );
        assert_eq!(
            writer
                .perform_ledger(&bytes(
                    &path,
                    LEDGER_PROTOCOL_VERSION,
                    LedgerOp::GoverningDataSources
                ))
                .await,
            LedgerReply::Sources(Vec::new()),
            "performed on the daemon's pool, which migrated the file"
        );
        assert!(path.exists());
        let other = directory.path().join("other.sqlite");
        assert!(matches!(
            writer
                .perform_ledger(&bytes(
                    &other,
                    LEDGER_PROTOCOL_VERSION,
                    LedgerOp::GoverningDataSources
                ))
                .await,
            LedgerReply::Unsupported(_)
        ));
        assert!(matches!(
            writer
                .perform_ledger(&bytes(&path, LEDGER_PROTOCOL_VERSION + 1, LedgerOp::Hello))
                .await,
            LedgerReply::Unsupported(_)
        ));
        assert!(llm_api_proxy::session_ledger_wire::is_ledger_payload(
            &bytes(&path, LEDGER_PROTOCOL_VERSION, LedgerOp::Hello)
        ));
    }

    #[tokio::test]
    async fn a_hello_opens_no_database() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&database);
        let reply = writer.perform(&request(&database, "run-1", SessionOp::Hello)).await;
        assert_eq!(reply, SessionWriteReply::Done);
        assert!(
            !database.exists(),
            "a Hello must not create or open the database"
        );
    }

    #[tokio::test]
    async fn a_request_for_another_database_is_declined() {
        let dir = tempfile::tempdir().expect("temp dir");
        let owned = dir.path().join("daemon.sqlite");
        let other = dir.path().join("other.sqlite");
        let writer = DaemonSessionWriter::new(&owned);
        let reply = writer.perform(&request(&other, "run-1", SessionOp::Hello)).await;
        assert!(
            matches!(reply, SessionWriteReply::Unsupported { .. }),
            "{reply:?}"
        );
    }

    #[tokio::test]
    async fn a_request_of_another_version_is_declined() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&database);
        let payload = serde_json::to_vec(&SessionWriteRequest {
            version: SESSION_WRITE_PROTOCOL_VERSION + 1,
            database: database.clone(),
            run_id: "run-1".to_string(),
            reviewers: Vec::new(),
            launch_baseline_wait_ms: None,
            op: SessionOp::Hello,
        })
        .expect("encode");
        let reply = writer.perform(&payload).await;
        assert!(
            matches!(reply, SessionWriteReply::Unsupported { .. }),
            "{reply:?}"
        );
    }

    #[tokio::test]
    async fn a_payload_that_is_not_a_request_is_declined() {
        let dir = tempfile::tempdir().expect("temp dir");
        let writer = DaemonSessionWriter::new(&dir.path().join("daemon.sqlite"));
        let reply = writer.perform(b"{\"not\":\"a request\"}").await;
        assert!(
            matches!(reply, SessionWriteReply::Unsupported { .. }),
            "{reply:?}"
        );
    }

    /// The daemon registers the run on its own pool, answers reads from the
    /// same state, and forgets the run once it has ended.
    #[tokio::test]
    async fn a_run_registered_through_the_writer_is_recorded_and_forgotten_when_it_ends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&database);

        let registered = writer
            .perform(&request(
                &database,
                "run-1",
                SessionOp::RegisterRun {
                    summary: "writer test".to_string(),
                    repo_root: dir.path().to_path_buf(),
                    agent: AgentSoftware::Acp,
                    reviewers: Vec::new(),
                },
            ))
            .await;
        assert_eq!(registered, SessionWriteReply::Done);
        assert_eq!(
            writer.runs_held().await,
            1,
            "the run's state is held while it runs"
        );

        let status = writer.perform(&request(&database, "run-1", SessionOp::RunStatus)).await;
        assert_eq!(
            status,
            SessionWriteReply::Status {
                value: Some("running".to_string())
            }
        );

        let ended = writer
            .perform(&request(
                &database,
                "run-1",
                SessionOp::EndRunDormant {
                    end: crate::run_sessions::DormantEnd::Stopped,
                },
            ))
            .await;
        assert_eq!(ended, SessionWriteReply::Done);
        assert_eq!(
            writer.runs_held().await,
            0,
            "an ended run's state is forgotten"
        );

        let status = writer.perform(&request(&database, "run-1", SessionOp::RunStatus)).await;
        assert_eq!(
            status,
            SessionWriteReply::Status {
                value: Some("stopped".to_string())
            },
            "the row, not the daemon's memory, holds the outcome"
        );
    }

    /// A seeded session's record (`ah session new --seed-from`) is written
    /// by the daemon that owns the database: a wrapper whose daemon performs
    /// its writes has no pool of its own to write it with.
    #[tokio::test]
    async fn a_seed_record_is_written_through_the_writer() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&database);
        let registered = writer
            .perform(&request(
                &database,
                "seeded-1",
                SessionOp::RegisterRun {
                    summary: "seed writer test".to_string(),
                    repo_root: dir.path().to_path_buf(),
                    agent: AgentSoftware::Claude,
                    reviewers: Vec::new(),
                },
            ))
            .await;
        assert_eq!(registered, SessionWriteReply::Done);
        let seed = crate::session_seed::SeededFrom {
            parent_session_id: "parent-1".to_string(),
            mode: ah_domain_types::AhrImportMode::Native,
            source_agent: Some("claude-code".to_string()),
            target_agent: "claude-code".to_string(),
            covered_event_seq: 3,
            capability_revision: "rev-1".to_string(),
            artifact_digest: Some("sha256:00".to_string()),
            lossless: true,
            native_session_id: Some("11111111-2222-4333-8444-555555555555".to_string()),
        };
        let mut affinity = ah_domain_types::SessionAccountAffinity::default();
        affinity.bind(
            "work",
            None,
            ah_domain_types::AccountLineageReason::ForkInherited,
            1,
        );
        let recorded = writer
            .perform(&request(
                &database,
                "seeded-1",
                SessionOp::RecordSeed {
                    seed: seed.clone(),
                    affinity: Some(affinity),
                },
            ))
            .await;
        assert_eq!(recorded, SessionWriteReply::Done);
        let runs = RunSessions::with_database_path(&database, "seeded-1").await.expect("open");
        let tenant = ah_local_db::TenantContext::default();
        let store =
            ah_local_db::SessionStore::new(runs.database_for_tests().database().pool(), &tenant);
        let row = store.get("seeded-1").await.expect("read").expect("the row");
        assert_eq!(row.forked_from_session_id.as_deref(), Some("parent-1"));
        let cfg: serde_json::Value =
            serde_json::from_str(row.runtime_config.as_deref().expect("runtime_config"))
                .expect("JSON");
        assert_eq!(cfg["seededFrom"]["parentSessionId"], "parent-1", "{cfg}");
        assert_eq!(row.associated_account.as_deref(), Some("work"));
    }

    /// Two wrappers' runs share the daemon's one pool and do not see each
    /// other's state.
    #[tokio::test]
    async fn two_runs_are_two_entries_on_one_database() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let writer = DaemonSessionWriter::new(&database);
        for run in ["run-a", "run-b"] {
            let reply = writer
                .perform(&request(
                    &database,
                    run,
                    SessionOp::RegisterRun {
                        summary: "two runs".to_string(),
                        repo_root: dir.path().to_path_buf(),
                        agent: AgentSoftware::Acp,
                        reviewers: Vec::new(),
                    },
                ))
                .await;
            assert_eq!(reply, SessionWriteReply::Done);
        }
        assert_eq!(writer.runs_held().await, 2);
    }
}
