// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wrapper's half of "the daemon is the only writer of `daemon.sqlite`"
//! for the session registry (RA-M1b S2,
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`;
//! `specs/Auto-Daemonization.md` § "Work that runs once per host").
//!
//! [`crate::run_sessions::RunSessions`] registers a run's session, records its
//! owner pid and workspace, and settles it. Each of those used to be a write
//! this process made on a pool of its own (up to 10 connections, plus
//! `state.db`). While a daemon runs, each is now one [`SessionWriteRequest`]
//! over the daemon's control socket (`ControlRequest::SessionWrite`), and the
//! daemon (`crate::daemon::session_writer`) performs it with the same code on
//! its own pool. The request names the operation, not SQL: the registry's
//! rules (name handles, terminal ordering, the Git baseline) stay in
//! `RunSessions`, which runs on whichever side owns the file.
//!
//! ## When the daemon is not there
//!
//! [`SessionWriteRoute::call`] answers [`Unavailable`] when no daemon runs,
//! its control socket cannot be dialled, the daemon predates the request (it
//! closes the connection on the unknown union tag), it declines the peer (a
//! sandboxed process) or declines the request ([`SessionWriteReply::Unsupported`]).
//! `RunSessions` then does the write itself, on a pool it opens at that moment
//! with one connection ([`crate::run_sessions`]), exactly as before. A daemon
//! that accepted the request and did not answer in time is *busy*, not absent:
//! writing the same file from here would queue behind the same lock, so that
//! is a failure the caller reports, as the queue forwarder does.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::{AgentSoftware, SessionPriority};
use ah_notification_routing::{ChildSessionStatus, TerminalOutcome};
use serde::{Deserialize, Serialize};

/// The version of the request this module and the daemon's executor speak. A
/// daemon that speaks another version answers [`SessionWriteReply::Unsupported`]
/// and the wrapper writes the registry itself. Defined beside the registry
/// operations in `ah-core`, which the crates below this one send.
pub use ah_core::session_registry_wire::{RegistryOp, SESSION_WRITE_PROTOCOL_VERSION};

/// How long a wrapper waits for the daemon to perform an operation that does
/// no Git capture. Past it the daemon is busy on its own database, which is a
/// failure, not an absence ([module docs](self)).
pub const SESSION_WRITE_DEADLINE: Duration = Duration::from_secs(60);

/// [`TerminalOutcome`] on the wire (the notification crate keeps it free of
/// serde).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireOutcome {
    Succeeded,
    Failed,
    Cancelled,
    Stopped,
    Interrupted,
}

impl From<TerminalOutcome> for WireOutcome {
    fn from(outcome: TerminalOutcome) -> Self {
        match outcome {
            TerminalOutcome::Succeeded => Self::Succeeded,
            TerminalOutcome::Failed => Self::Failed,
            TerminalOutcome::Cancelled => Self::Cancelled,
            TerminalOutcome::Stopped => Self::Stopped,
            TerminalOutcome::Interrupted => Self::Interrupted,
        }
    }
}

impl From<WireOutcome> for TerminalOutcome {
    fn from(outcome: WireOutcome) -> Self {
        match outcome {
            WireOutcome::Succeeded => Self::Succeeded,
            WireOutcome::Failed => Self::Failed,
            WireOutcome::Cancelled => Self::Cancelled,
            WireOutcome::Stopped => Self::Stopped,
            WireOutcome::Interrupted => Self::Interrupted,
        }
    }
}

/// [`ChildSessionStatus`] on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireChildStatus {
    Running,
    Finished,
    Released(WireOutcome),
    Reclaimed,
}

impl From<ChildSessionStatus> for WireChildStatus {
    fn from(status: ChildSessionStatus) -> Self {
        match status {
            ChildSessionStatus::Running => Self::Running,
            ChildSessionStatus::Finished => Self::Finished,
            ChildSessionStatus::Released(outcome) => Self::Released(outcome.into()),
            ChildSessionStatus::Reclaimed => Self::Reclaimed,
        }
    }
}

impl From<WireChildStatus> for ChildSessionStatus {
    fn from(status: WireChildStatus) -> Self {
        match status {
            WireChildStatus::Running => Self::Running,
            WireChildStatus::Finished => Self::Finished,
            WireChildStatus::Released(outcome) => Self::Released(outcome.into()),
            WireChildStatus::Reclaimed => Self::Reclaimed,
        }
    }
}

/// [`crate::run_sessions::LaunchRunDescriptor`] with owned fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchWire {
    pub unit: String,
    pub role: String,
    pub worker_noun: String,
    pub prompt: String,
    pub workspace_path: PathBuf,
    pub workspace_provider: Option<String>,
    /// Absent from a launcher that predates it, which records no decision
    /// (read as off).
    #[serde(default)]
    pub continuous_snapshots: Option<ah_rest_api_contract::ContinuousSnapshots>,
    pub agent: Option<AgentSoftware>,
    pub workers: Vec<String>,
    pub priority: SessionPriority,
    /// Absent from a launcher that predates it, whose session then reads
    /// `unknown` (FES-AREQ10).
    #[serde(default)]
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
    pub description: Option<String>,
    pub name: Option<crate::run_sessions::RequestedName>,
    pub manager: Option<ah_rest_api_contract::ManagerRequest>,
}

/// One operation of [`crate::run_sessions::RunSessions`], named by the method
/// it is the call of.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SessionOp {
    /// Does nothing: asks whether the daemon performs session writes at all.
    /// A wrapper sends it when it opens, to choose between the daemon and a
    /// pool of its own before it has anything to write.
    Hello,
    RegisterRun {
        summary: String,
        repo_root: PathBuf,
        agent: AgentSoftware,
        reviewers: Vec<String>,
    },
    /// `register_launch` is `try_register_launch` plus a complaint, so one
    /// operation carries both.
    TryRegisterLaunch {
        descriptor: LaunchWire,
    },
    /// [`crate::run_sessions::RunSessions::try_register_launch_in_catalog_workspace`]:
    /// the session a connector launch with no session id registers, in the
    /// catalog workspace that enrolled its checkout
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", "The workspace whose policy the registered session reads").
    ///
    /// An operation of its own, not a field of [`Self::TryRegisterLaunch`]: a
    /// daemon that predates it cannot decode it and answers `Unsupported`, so
    /// the launch refuses rather than run in a session registered without the
    /// match (one a defaulted field would have registered in no workspace,
    /// reading the tenant default).
    TryRegisterLaunchInCatalogWorkspace {
        descriptor: LaunchWire,
    },
    RegisterReviewers {
        reviewers: Vec<String>,
        workspace: PathBuf,
        agent: AgentSoftware,
    },
    RegisterReviewer {
        reviewer: String,
        workspace: PathBuf,
        console_log: Option<PathBuf>,
        agent: AgentSoftware,
    },
    SetReviewerState {
        reviewer: String,
        state: WireChildStatus,
    },
    FinishReviewer {
        reviewer: String,
        outcome: WireOutcome,
    },
    ReviewerWorkEnded {
        reviewer: String,
    },
    FinishRun {
        outcome: WireOutcome,
        children_released: bool,
        pending_phases: Vec<String>,
    },
    /// [`crate::run_sessions::RunSessions::record_catalog_workspace`]: record
    /// on the run's existing row the catalog workspace that enrolled the
    /// checkout `workspace_path` is in (a connector launch whose session its
    /// launcher registered). A daemon that predates it cannot decode it and
    /// answers `Unsupported`.
    RecordCatalogWorkspace {
        workspace_path: PathBuf,
    },
    /// `finish_run` and `stop_run` end in these two, so they have none of their
    /// own.
    EndRunDormant {
        end: crate::run_sessions::DormantEnd,
    },
    SpawnedBy,
    RunStatus,
    RunPriority,
    RecordOwnerPid {
        pid: u32,
    },
    /// `RunSessions::record_workspace`. The record's fields sit beside `op`,
    /// as they always have; those added after the first release
    /// (`working_copy`, `branch_id`, `transport`, `continuous_snapshots`)
    /// default when an older launcher omits them.
    RecordWorkspace(crate::run_sessions::WorkspaceRecord),
    /// `RunSessions::record_sandbox_spec`: the spec the session runs under
    /// and its digest (`specs/Sandboxing/Sandbox-Spec.md` § Crossing process
    /// boundaries).
    RecordSandboxSpec {
        /// The spec's canonical JSON form.
        spec: String,
        /// `sha256:<hex>` of it.
        digest: String,
    },
    /// `RunSessions::record_seed`: the parent and import record of a session
    /// `ah session new --seed-from` seeded, and the account affinity it
    /// inherits.
    RecordSeed {
        seed: crate::session_seed::SeededFrom,
        affinity: Option<ah_domain_types::SessionAccountAffinity>,
    },
    /// `RunSessions::refuse_a_held_name_for_launch`: the early name check of a
    /// launch (SH-AREQ5).
    RefuseAHeldName {
        requested: crate::run_sessions::RequestedName,
    },
    FinishLaunchBaseline {
        session_id: String,
    },
    ReconcileParentTask {
        session_id: String,
    },
    /// A named operation on the session registry, performed by the daemon on
    /// its own store: the hub's database on a PostgreSQL hub
    /// (`specs/Auto-Daemonization.md` § "Work that runs once per host", the
    /// registry's other readers and writers). Answered with
    /// [`SessionWriteReply::Registry`]; an older daemon cannot decode it and
    /// declines it.
    Registry(RegistryOp),
}

impl SessionOp {
    /// How long a wrapper waits for the daemon to perform this operation.
    /// `None` for the ones that capture Git state, which take as long as the
    /// workspace needs and bound themselves (`launch_baseline_wait`); the
    /// others are a few statements, so a daemon that has not answered in
    /// [`SESSION_WRITE_DEADLINE`] is waiting on its own database.
    pub fn deadline(&self) -> Option<Duration> {
        match self {
            Self::RegisterRun { .. }
            | Self::TryRegisterLaunch { .. }
            | Self::TryRegisterLaunchInCatalogWorkspace { .. }
            | Self::FinishRun { .. }
            | Self::EndRunDormant { .. }
            | Self::FinishLaunchBaseline { .. } => None,
            _ => Some(SESSION_WRITE_DEADLINE),
        }
    }

    /// Whether the operation ends the run, after which the daemon may forget
    /// what it holds for it (unless a Git baseline is still being captured).
    pub fn ends_run(&self) -> bool {
        matches!(self, Self::FinishRun { .. } | Self::EndRunDormant { .. })
    }
}

/// What a wrapper sends: one operation of one run, with the reviewers the
/// wrapper knows (the daemon keeps no state a wrapper cannot rebuild, so a
/// daemon that restarted mid-run still orders a parent's end after its
/// children's).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionWriteRequest {
    pub version: u32,
    /// The database the wrapper means. The daemon performs the write only on
    /// the file it owns.
    pub database: PathBuf,
    pub run_id: String,
    pub reviewers: Vec<String>,
    /// How long the launch waits for its Git baseline before its agent starts
    /// (`RunSessions::wait_for_launch_baselines_at_most`), when it said; the
    /// daemon's copy of the run applies it.
    pub launch_baseline_wait_ms: Option<u64>,
    pub op: SessionOp,
}

/// What the daemon answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum SessionWriteReply {
    /// Performed; the operation returns nothing.
    Done,
    /// [`SessionOp::SpawnedBy`].
    Strings { values: Vec<String> },
    /// [`SessionOp::RunStatus`].
    Status { value: Option<String> },
    /// [`SessionOp::RunPriority`]: `error` is set when the read failed.
    Priority {
        value: Option<SessionPriority>,
        error: Option<String>,
    },
    /// The launch's name is held by a live session
    /// ([`ah_local_db::Error::SessionNameHeld`]).
    NameHeld {
        name: String,
        holder_session_id: String,
    },
    /// The operation returns an error (`anyhow`), whose text this is.
    Failed { message: String },
    /// The answer to a [`SessionOp::Registry`] operation, as JSON of the type
    /// that operation names.
    Registry { value: serde_json::Value },
    /// A registry write the session's governing data sources refuse
    /// (`ah_local_db::Error::DataSourcePolicy`, SDS7): carried as itself, so
    /// the launcher refuses to launch exactly as it does over its own file.
    DataSourcePolicyRefused {
        refusal: ah_domain_types::DisjointDataSourcePolicy,
    },
    /// The daemon will not perform this: another database, another protocol
    /// version. The wrapper writes the registry itself.
    Unsupported { message: String },
}

/// The daemon did not perform the write and the wrapper should: the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

/// Why [`SessionWriteRoute::exchange`] returned no answer.
#[derive(Debug)]
pub(crate) enum Exchange {
    /// The daemon did not take the request; the caller writes the file.
    Unavailable(Unavailable),
    /// The daemon took it and did not answer in time; not retried, because the
    /// caller would wait on the same lock.
    TimedOut(std::time::Duration),
}

/// The route to the running daemon for one database.
#[derive(Debug, Clone)]
pub struct SessionWriteRoute {
    database: PathBuf,
    pid_file: PathBuf,
    /// Tests only: answers [`Self::call`] in place of a daemon, for tests
    /// that must time a daemon's absence and return (`run_sessions`' queue
    /// tests); the wire path has real-socket tests of its own.
    #[cfg(test)]
    stub: Option<StubRoute>,
    /// Tests only: a daemon's session writer in this process, handed each
    /// request exactly as the control socket would carry it.
    #[cfg(test)]
    in_process: Option<std::sync::Arc<crate::daemon::session_writer::DaemonSessionWriter>>,
    /// Tests only: while set, no daemon answers this route.
    #[cfg(test)]
    absent: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// Tests only: how a [`StubRoute`] answers one request.
#[cfg(test)]
pub(crate) type StubAnswer =
    dyn Fn(&SessionOp) -> Result<SessionWriteReply, Unavailable> + Send + Sync;

/// Tests only: a daemon that answers each request it is sent, or is absent.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct StubRoute(pub(crate) std::sync::Arc<StubAnswer>);

#[cfg(test)]
impl std::fmt::Debug for StubRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StubRoute")
    }
}

impl SessionWriteRoute {
    /// A route for `database` to the daemon this process resolves from its
    /// environment (`AH_DAEMON_PID_FILE`, then the default pid file).
    #[must_use]
    pub fn for_database(database: &Path) -> Self {
        Self::new(database, ah_server::paths::resolve_active_pid_file_path())
    }

    /// A route to the daemon named by `pid_file`. Exposed so a test can aim it
    /// at a daemon it started.
    #[must_use]
    pub fn new(database: &Path, pid_file: PathBuf) -> Self {
        Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            pid_file,
            #[cfg(test)]
            stub: None,
            #[cfg(test)]
            in_process: None,
            #[cfg(test)]
            absent: None,
        }
    }

    /// Tests only: a route for `database` that `stub` answers.
    #[cfg(test)]
    pub(crate) fn stubbed(database: &Path, stub: StubRoute) -> Self {
        Self {
            stub: Some(stub),
            ..Self::new(database, PathBuf::from("/nonexistent/stubbed.pid"))
        }
    }

    /// Tests only: this route, answered by no daemon while `absent` is set.
    #[cfg(test)]
    pub(crate) fn with_absence(
        mut self,
        absent: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.absent = Some(absent);
        self
    }

    /// Tests only: a route to `writer` in this process, which performs each
    /// request as its daemon would.
    #[cfg(test)]
    pub(crate) fn in_process(
        database: &Path,
        writer: std::sync::Arc<crate::daemon::session_writer::DaemonSessionWriter>,
    ) -> Self {
        Self {
            in_process: Some(writer),
            ..Self::new(database, PathBuf::from("/nonexistent/in-process.pid"))
        }
    }

    /// The database this route writes through the daemon.
    #[must_use]
    pub fn database(&self) -> &Path {
        &self.database
    }

    /// The control socket of the daemon the pid file names, when it is alive.
    fn running_control_socket(&self) -> Result<PathBuf, Unavailable> {
        match ah_server::pidfile::read_pid_file_opt(&self.pid_file) {
            Ok(Some(pid_file)) if ah_server::pidfile::is_pid_alive(pid_file.pid) => {
                Ok(pid_file.control_sock)
            }
            Ok(_) => Err(Unavailable(format!(
                "no daemon is running (pid file {})",
                self.pid_file.display()
            ))),
            Err(error) => Err(Unavailable(format!(
                "the daemon's pid file {} cannot be read: {error:#}",
                self.pid_file.display()
            ))),
        }
    }

    /// Ask whether a daemon performs session writes: [`SessionOp::Hello`].
    pub async fn probe(&self, run_id: &str) -> Result<(), Unavailable> {
        match self.call(run_id, &[], None, SessionOp::Hello).await? {
            SessionWriteReply::Done => Ok(()),
            other => Err(Unavailable(format!(
                "the daemon answered Hello with {other:?}"
            ))),
        }
    }

    /// Send `payload` to the running daemon as a `SessionWrite` request and
    /// return the `Ok` value of its answer. The transport every kind of write
    /// that rides this request shares (the registry's, and RA-M1b S4c's limit
    /// observations).
    pub(crate) async fn exchange(
        &self,
        payload: Vec<u8>,
        deadline: Option<std::time::Duration>,
    ) -> Result<serde_json::Value, Exchange> {
        let socket = self.running_control_socket().map_err(Exchange::Unavailable)?;
        let stream = ah_ipc::connect(&socket).await.map_err(|error| {
            Exchange::Unavailable(Unavailable(format!(
                "the daemon's control socket {} cannot be dialled: {error}",
                socket.display()
            )))
        })?;
        let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
        let exchange = ah_server::rpc::client::session_write_on_stream(&mut stream, payload);
        let answer = match deadline {
            Some(deadline) => match tokio::time::timeout(deadline, exchange).await {
                Ok(answer) => answer,
                Err(_elapsed) => return Err(Exchange::TimedOut(deadline)),
            },
            None => exchange.await,
        };
        answer.map_err(|message| Exchange::Unavailable(Unavailable(message)))
    }

    /// Send `op` of `run_id` to the daemon and return its reply.
    ///
    /// `Err` means the daemon did not perform it and the caller writes the
    /// registry itself (see the module docs); `Ok` is the daemon's answer,
    /// which may itself be a failure ([`SessionWriteReply::Failed`]).
    pub async fn call(
        &self,
        run_id: &str,
        reviewers: &[String],
        launch_baseline_wait_ms: Option<u64>,
        op: SessionOp,
    ) -> Result<SessionWriteReply, Unavailable> {
        #[cfg(test)]
        if self
            .absent
            .as_ref()
            .is_some_and(|absent| absent.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(Unavailable("no daemon answers (test)".to_string()));
        }
        #[cfg(test)]
        if let Some(stub) = &self.stub {
            return (stub.0)(&op);
        }
        let deadline = op.deadline();
        let payload = serde_json::to_vec(&SessionWriteRequest {
            version: SESSION_WRITE_PROTOCOL_VERSION,
            database: self.database.clone(),
            run_id: run_id.to_string(),
            reviewers: reviewers.to_vec(),
            launch_baseline_wait_ms,
            op,
        })
        .map_err(|error| Unavailable(format!("encode the session write: {error}")))?;
        #[cfg(test)]
        if let Some(writer) = &self.in_process {
            return Ok(writer.perform_registry(&payload).await);
        }
        let value = match self.exchange(payload, deadline).await {
            Ok(value) => value,
            Err(Exchange::Unavailable(unavailable)) => return Err(unavailable),
            Err(Exchange::TimedOut(deadline)) => {
                return Ok(SessionWriteReply::Failed {
                    message: format!(
                        "the daemon did not perform the registry write within {}s: its \
                         database (daemon.sqlite) is locked by another writer or is slow; \
                         the write was not retried from this process because it would wait \
                         on the same lock",
                        deadline.as_secs()
                    ),
                });
            }
        };
        serde_json::from_value::<SessionWriteReply>(value)
            .map_err(|error| Unavailable(format!("decode the daemon's reply: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The session-write payload a registry operation is sent with from below
    /// `ah-cli` (`ah_core::session_registry_wire`, the recorder's and the
    /// TUI's registry reads) is the one `SessionWriteRequest` encodes, and the
    /// reply is read the way `SessionWriteReply` writes it.
    #[test]
    fn the_registry_payload_built_below_ah_cli_is_the_requests_own() {
        use ah_core::session_registry_wire::{registry_reply_value, registry_request_payload};
        let database = PathBuf::from("/state/daemon.sqlite");
        for op in [
            RegistryOp::AccountAffinity {
                session_id: "ses-1".to_string(),
            },
            RegistryOp::LiveAccountSessionCounts,
        ] {
            let ours = serde_json::to_value(SessionWriteRequest {
                version: SESSION_WRITE_PROTOCOL_VERSION,
                database: database.clone(),
                run_id: "registry-read".to_string(),
                reviewers: Vec::new(),
                launch_baseline_wait_ms: None,
                op: SessionOp::Registry(op.clone()),
            })
            .expect("encode the request");
            let theirs: serde_json::Value = serde_json::from_slice(
                &registry_request_payload(&database, "registry-read", &op).expect("encode"),
            )
            .expect("decode");
            assert_eq!(ours, theirs);
        }
        let reply = |reply: SessionWriteReply| {
            registry_reply_value(serde_json::to_value(reply).expect("encode the reply"))
        };
        assert_eq!(
            reply(SessionWriteReply::Registry {
                value: serde_json::Value::Bool(true)
            }),
            Ok(serde_json::Value::Bool(true))
        );
        assert!(
            reply(SessionWriteReply::Failed {
                message: "no".to_string()
            })
            .is_err()
        );
        assert!(
            reply(SessionWriteReply::Unsupported {
                message: "old".to_string()
            })
            .is_err()
        );
    }

    #[test]
    fn every_outcome_round_trips_through_the_wire() {
        for outcome in [
            TerminalOutcome::Succeeded,
            TerminalOutcome::Failed,
            TerminalOutcome::Cancelled,
            TerminalOutcome::Stopped,
            TerminalOutcome::Interrupted,
        ] {
            assert_eq!(TerminalOutcome::from(WireOutcome::from(outcome)), outcome);
        }
    }

    #[test]
    fn every_child_status_round_trips_through_the_wire() {
        for status in [
            ChildSessionStatus::Running,
            ChildSessionStatus::Finished,
            ChildSessionStatus::Released(TerminalOutcome::Cancelled),
        ] {
            assert_eq!(
                ChildSessionStatus::from(WireChildStatus::from(status)),
                status
            );
        }
    }

    #[test]
    fn a_request_survives_json() {
        let request = SessionWriteRequest {
            version: SESSION_WRITE_PROTOCOL_VERSION,
            database: PathBuf::from("/tmp/daemon.sqlite"),
            run_id: "run-1".to_string(),
            reviewers: vec!["security".to_string()],
            launch_baseline_wait_ms: Some(2_000),
            op: SessionOp::FinishRun {
                outcome: WireOutcome::Succeeded,
                children_released: true,
                pending_phases: vec!["end".to_string()],
            },
        };
        let json = serde_json::to_vec(&request).expect("encode");
        let back: SessionWriteRequest = serde_json::from_slice(&json).expect("decode");
        assert_eq!(back.run_id, "run-1");
        assert!(back.op.ends_run());
        assert_eq!(
            back.op.deadline(),
            None,
            "a run's end has no wrapper-side deadline"
        );
    }

    /// A launcher that predates `working_copy`, `branch_id`, `transport` and
    /// `continuous_snapshots` sends a `RecordWorkspace` without them; the
    /// daemon still reads it, as a record of none of them (no opt-in, so
    /// off).
    #[test]
    fn an_older_record_workspace_without_the_newer_fields_still_decodes() {
        let older = serde_json::json!({
            "op": "record_workspace",
            "provider": "zfs",
            "mount_path": "/w/repo",
            "bound_clone": null,
        });
        match serde_json::from_value::<SessionOp>(older).expect("decode an older op") {
            SessionOp::RecordWorkspace(record) => {
                assert_eq!(
                    record,
                    crate::run_sessions::WorkspaceRecord::new("zfs", "/w/repo")
                );
            }
            other => panic!("decoded as {other:?}"),
        }
    }

    /// The record's fields travel beside `op`, as the older op's did, so a
    /// daemon that predates the newer fields still reads the ones it knows;
    /// the opt-in is spelled `on`/`off`.
    #[test]
    fn a_record_workspace_carries_its_fields_beside_the_op() {
        let record = crate::run_sessions::WorkspaceRecord {
            bound_clone: Some(("/clones/x".into(), "pool/x".to_string())),
            working_copy: Some("cow-overlay".to_string()),
            branch_id: Some("br-1".to_string()),
            transport: Some("fuse".to_string()),
            continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::Off),
            ..crate::run_sessions::WorkspaceRecord::new("agentharborfs", "/w/branch")
        };
        let json =
            serde_json::to_value(SessionOp::RecordWorkspace(record.clone())).expect("encode");
        assert_eq!(json["op"], "record_workspace", "{json}");
        assert_eq!(json["provider"], "agentharborfs", "{json}");
        assert_eq!(json["mount_path"], "/w/branch", "{json}");
        assert_eq!(
            json["bound_clone"],
            serde_json::json!(["/clones/x", "pool/x"]),
            "{json}"
        );
        assert_eq!(json["working_copy"], "cow-overlay", "{json}");
        assert_eq!(json["branch_id"], "br-1", "{json}");
        assert_eq!(json["transport"], "fuse", "{json}");
        assert_eq!(json["continuous_snapshots"], "off", "{json}");
        match serde_json::from_value::<SessionOp>(json).expect("decode") {
            SessionOp::RecordWorkspace(back) => assert_eq!(back, record),
            other => panic!("decoded as {other:?}"),
        }
    }

    /// A `LaunchWire` from a launcher that predates `continuous_snapshots`
    /// decodes with no decision recorded.
    #[test]
    fn an_older_launch_wire_without_the_opt_in_still_decodes() {
        let wire = LaunchWire {
            unit: "claude".to_string(),
            role: "launch".to_string(),
            worker_noun: "workers".to_string(),
            prompt: "p".to_string(),
            workspace_path: "/w".into(),
            workspace_provider: Some("zfs".to_string()),
            continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::On),
            agent: None,
            workers: Vec::new(),
            priority: Default::default(),
            origin_front_end: Default::default(),
            description: None,
            name: None,
            manager: None,
        };
        let mut json = serde_json::to_value(&wire).expect("encode");
        assert_eq!(json["continuous_snapshots"], "on", "{json}");
        json.as_object_mut().expect("an object").remove("continuous_snapshots");
        let older: LaunchWire = serde_json::from_value(json).expect("decode an older wire");
        assert_eq!(older.continuous_snapshots, None);
        assert_eq!(older.workspace_provider.as_deref(), Some("zfs"));
    }

    #[test]
    fn a_registry_write_without_git_capture_has_a_deadline() {
        assert_eq!(
            SessionOp::RecordOwnerPid { pid: 1 }.deadline(),
            Some(SESSION_WRITE_DEADLINE)
        );
    }

    #[test]
    fn a_missing_daemon_is_unavailable_not_a_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let route = SessionWriteRoute::new(
            &dir.path().join("daemon.sqlite"),
            dir.path().join("no-such.pid"),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        let answer = runtime.block_on(route.call("run-1", &[], None, SessionOp::Hello));
        assert!(matches!(answer, Err(Unavailable(_))), "{answer:?}");
    }
}
