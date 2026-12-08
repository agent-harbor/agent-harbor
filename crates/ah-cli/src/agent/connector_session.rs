// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session a launch's connectors run in
//! (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
//! session", "A launch with no session id"; operator answers to open questions
//! 13 and 17, option (a), and the ruling on the session it registers, option
//! (i)).
//!
//! Every connector call belongs to a session: the gateway decides a read from
//! the session's effective capability policy (APR-AREQ11) and holds a
//! write-gated call as a proposal bound to it (decision B). A launch that
//! enables a connector (any Extension with a `[connector_policy]`) therefore
//! needs a non-blank session id. When it was given one (`--session-id`,
//! `AH_SESSION_ID`, or a sub-session report's), that is the session.
//! Otherwise it asks the local daemon to register one before anything is
//! translated, written or injected, and passes its id to each gateway as
//! `--session` ([`connector_launch_session`]).
//!
//! # What the daemon is asked
//!
//! The daemon already registers the session row of a foreground launch for
//! the launcher that asks it: the `TryRegisterLaunch` session write over its
//! control socket (RA-M1b S2, [`crate::session_write`]), which writes the row
//! in the database the daemon owns and serves its REST API from. That row is
//! a session the server holds, `running`, with the launch's workspace as its
//! workspace, so the server answers its effective policy
//! (`GET /api/v1/sessions/{id}/capability-policy`) and holds its proposals.
//! This module reuses that request and adds none:
//!
//! 1. `TryRegisterLaunch` for a fresh id, the launch's workspace and agent;
//! 2. `RunStatus` for the same id, because the registration is best-effort on
//!    the daemon's side (a row it could not write is reported to its log and
//!    answered `Done`), and a launch must not run a connector for a session
//!    the server does not hold.
//!
//! Unlike every other writer of the registry, the launch does **not** fall
//! back to writing the database itself when no daemon answers: the session
//! must be one the daemon's server holds, which a row written beside a daemon
//! that is not running is not. So the launch is refused, naming the
//! connector, when no daemon answers (saying so) or when the daemon answers
//! and holds no session afterwards (naming the daemon's error).
//!
//! # The session's workspace
//!
//! The registration asks the daemon to register the session in the catalog
//! workspace that enrolled the launch's checkout
//! (`SessionOp::TryRegisterLaunchInCatalogWorkspace`,
//! [`crate::run_sessions::RunSessions::try_register_launch_in_catalog_workspace`]),
//! so the gateway reads that workspace's policy; a checkout no workspace
//! enrolled reads the tenant default, and one that more than one enrolled is
//! refused by the daemon, which names them (§ "The workspace whose policy the
//! registered session reads").
//!
//! # The agent runs in it, and it ends with the agent
//!
//! The launch passes the registered id to each gateway as `--session` and to
//! the agent as its `AH_SESSION_ID` (§ "The agent runs in the registered
//! session"), and waits for the agent to settle the row with the agent's end
//! ([`RegisteredConnectorSession::launched`],
//! `crate::agent::start::AgentStartArgs::adopted_session_row`). The handle
//! ([`RegisteredConnectorSession`]) settles the row through the same daemon,
//! as `failed`, when the launch ends without that: refused after the
//! registration, or failed before its agent ended.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::AgentSoftware;
use ah_notification_routing::TerminalOutcome;
use anyhow::Result;

use crate::agent::extensions_launch::ResolvedExtension;
use crate::session_write::{
    LaunchWire, SessionOp, SessionWriteReply, SessionWriteRoute, Unavailable,
};

/// The session row's `unit` (the command the row records): this registration
/// is made by `ah agent start` for its connectors.
const CONNECTOR_SESSION_UNIT: &str = "agent start";

/// How long settling a registered session at the end of a launch may take.
/// The launch is over by then; a daemon that does not answer in this time is
/// left to settle the row itself (its startup sweep stops a `running` row
/// whose launcher is gone).
const SETTLE_DEADLINE: Duration = Duration::from_secs(10);

/// The session a launch's connectors run in.
#[derive(Debug)]
pub struct ConnectorLaunchSession {
    id: Option<String>,
    registered: Option<RegisteredConnectorSession>,
}

impl ConnectorLaunchSession {
    /// The session id each connector's gateway gets as `--session`; `None`
    /// only for a launch without a connector that was given no session.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The session this launch registered with the daemon, when it had to;
    /// held for the launch's lifetime ([`RegisteredConnectorSession`]).
    #[must_use]
    pub fn take_registration(&mut self) -> Option<RegisteredConnectorSession> {
        self.registered.take()
    }
}

/// A session the daemon registered for this launch's connectors, which the
/// launch's agent runs in.
///
/// The launch settles it from its result ([`RunSettlement::settle`]), or, in
/// an arm that waits for its agent and ends the process, with the agent's end
/// ([`Self::adopted_row_location`]). Dropping the handle unsettled (a launch
/// refused after the registration, or one that returns without settling it)
/// settles the row `failed` through the daemon, while the daemon holds it
/// `running` or `stopping`. A process that dies outright, or panics in a
/// release build (which aborts, running no `Drop`), settles nothing: the
/// daemon's next start settles the row, like any `running` row whose launcher
/// is gone.
#[derive(Debug)]
pub struct RegisteredConnectorSession {
    route: SessionWriteRoute,
    id: String,
    /// The launch's stop-signal handling, installed before the registration
    /// was asked for and watching the row once the daemon held it
    /// (`crate::agent::launch_wait::PendingStopSignals`): a stop signal before
    /// the agent is spawned settles the row and ends the launch. The launch
    /// takes it over when it hands execution to its agent, and the settlement
    /// takes it before it writes ([`Self::settle_end`]), so no late signal
    /// writes over the agent's end.
    stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,
    /// The launch settled the row ([`Self::settle_end`]): dropping the handle
    /// settles nothing.
    settled: bool,
}

/// How the agent of a launch that runs in a registered session ended, as the
/// launch's result says ([`RunSettlement::settle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisteredRunEnd {
    /// The launch returned successfully: `completed`.
    Succeeded,
    /// The launch failed after its agent started (a non-zero exit it
    /// observed): `interrupted`, as every launch reads such an end
    /// (`specs/Session-Activity-States.md` § "How an execution ends",
    /// decision 2).
    Interrupted,
    /// The launch failed before its agent started: `failed`.
    Failed,
}

/// The one place a launch settles the session it registered for its
/// connectors with its run's outcome (`specs/Department-SaaS-Connectors.md`
/// § "How the launch asks, and how long the session lives"), as
/// `crate::session_priority::LaunchAdoption::settle` settles a row a launch
/// registered for its priority: `AgentStartArgs::run` holds one, the launch
/// hands it the registration and says when its agent starts, and `run`
/// settles it from its result ([`Self::settle`]).
///
/// A launch arm that waits for its agent and ends the process
/// (`process::exit`) settles the row itself, with the agent's end, before it
/// exits (the row is `AgentStartArgs::adopted_session_row`); this one then
/// never runs. The handle's `Drop` is the backstop for a launch that returns
/// without settling it; a release build aborts on a panic, running no `Drop`,
/// and the daemon's next start settles that row.
#[derive(Debug, Clone, Default)]
pub struct RunSettlement {
    registered: std::sync::Arc<std::sync::Mutex<Option<RegisteredConnectorSession>>>,
    agent_started: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RunSettlement {
    /// Hold `registered` until the launch's result settles it.
    pub fn hold(&self, registered: RegisteredConnectorSession) {
        let mut slot = self.registered.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(registered);
    }

    /// The flag the launch raises when it hands execution to its agent
    /// (`crate::session_settle::LaunchPreparation::handoff`).
    #[must_use]
    pub fn agent_started_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.agent_started)
    }

    /// How a launch whose result is `result` ended ([`RegisteredRunEnd`]).
    #[must_use]
    pub fn end_of<T>(&self, result: &Result<T>) -> RegisteredRunEnd {
        let started = self.agent_started.load(std::sync::atomic::Ordering::SeqCst);
        match (result.is_ok(), started) {
            (true, _) => RegisteredRunEnd::Succeeded,
            (false, true) => RegisteredRunEnd::Interrupted,
            (false, false) => RegisteredRunEnd::Failed,
        }
    }

    /// Settle the registered session, if the launch held one, from the
    /// launch's `result` ([`Self::end_of`]), through the daemon that
    /// registered it ([`RegisteredConnectorSession::settle_end`]).
    pub async fn settle<T>(&self, result: &Result<T>) {
        let end = self.end_of(result);
        let registered =
            self.registered.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(registered) = registered {
            registered.settle_end(end).await;
        }
    }
}

impl RegisteredConnectorSession {
    /// The registered session's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where the row lives, for the launch to settle it with its agent's end
    /// (`crate::agent::start::AgentStartArgs::adopted_session_row`).
    #[must_use]
    pub fn adopted_row_location(&self) -> crate::session_priority::AdoptedRowLocation {
        crate::session_priority::AdoptedRowLocation::registered(&self.id, self.route.clone())
    }

    /// The stop-signal handling watching this row, which the launch hands to
    /// its agent's run (`AgentStartArgs::launch_stop_signals`).
    #[must_use]
    pub fn stop_signals(&self) -> Option<crate::agent::launch_wait::AdoptedStopSignals> {
        self.stop_signals.clone()
    }

    /// Settle the row with `end` through the daemon that registered it, while
    /// the daemon holds it `running` or `stopping` ([`settle_registered`]).
    /// The stop-signal handling is taken first and held while the row is
    /// written: a signal now is this launch's, and the watcher, which would
    /// settle the row `stopped`, writes nothing over the agent's end. With no
    /// daemon answering, the row is left to the daemon's startup sweep and
    /// that is reported; the launch never writes it itself.
    ///
    /// A launch reaches this with the handling still installed only when it
    /// ended before handing execution to its agent (an error before the
    /// handoff, which releases it). The handling is then released here, once
    /// the row is written, with each signal's default action restored: no arm
    /// ran, so nothing registered these signals through
    /// `signal-hook-registry` after the handling
    /// (`crate::agent::launch_wait::HandedOver::release`), and without the
    /// restore they would stay ignored for the rest of the process. A stop
    /// signal that reached the launch meanwhile then ends it by that signal.
    pub async fn settle_end(mut self, end: RegisteredRunEnd) {
        self.settled = true;
        let held = match self.stop_signals.take() {
            Some(stop_signals) => stop_signals.take().await,
            None => None,
        };
        settle_registered(&self.route, &self.id, end).await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(received) = held.and_then(|held| held.release(true)) {
            crate::agent::launch_wait::die_by(received.signal);
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = held;
    }
}

impl Drop for RegisteredConnectorSession {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let route = self.route.clone();
        let id = self.id.clone();
        // Drop is synchronous and may run on a runtime's worker, where a
        // nested `block_on` panics; the settlement runs on a thread of its
        // own with its own runtime, bounded by `SETTLE_DEADLINE`.
        let settled = std::thread::Builder::new()
            .name("ah-connector-session-settle".to_string())
            .spawn(move || -> std::result::Result<(), String> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("start a runtime: {error}"))?;
                // The timeout is created inside the runtime: its timer needs
                // the runtime's time driver, which `block_on` enters.
                runtime
                    .block_on(async {
                        tokio::time::timeout(
                            SETTLE_DEADLINE,
                            settle_registered(&route, &id, RegisteredRunEnd::Failed),
                        )
                        .await
                    })
                    .map_err(|_| {
                        format!(
                            "the daemon did not answer within {}s",
                            SETTLE_DEADLINE.as_secs()
                        )
                    })
            });
        match settled.map(std::thread::JoinHandle::join) {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(why))) => tracing::warn!(
                target: "ah::agent::extensions",
                session = %self.id,
                "could not settle the connector session this launch registered: {why}"
            ),
            Ok(Err(_)) | Err(_) => tracing::warn!(
                target: "ah::agent::extensions",
                session = %self.id,
                "could not settle the connector session this launch registered: the settling \
                 thread did not run to completion"
            ),
        }
    }
}

/// Settle the registered session `id` with `end` through the daemon `route`
/// names, while the daemon holds the row `running` or `stopping`. A row
/// already settled (terminal, or dormant: `stopped`, `interrupted`), and a
/// row that does not exist (a registration the daemon refused), are left as
/// they are. `settle_launch_session` and `settle_interrupted_launch_session`
/// keep an operator's stop. With no daemon answering, nothing is written: the
/// daemon's next start settles the row.
async fn settle_registered(route: &SessionWriteRoute, id: &str, end: RegisteredRunEnd) {
    let sessions = crate::run_sessions::RunSessions::through_daemon_only(route.clone(), id);
    match sessions.run_status().await.as_deref() {
        Some("running" | "stopping") => {}
        Some(_) => return,
        None => {
            tracing::warn!(
                target: "ah::agent::extensions",
                session = %id,
                "no daemon answered with the connector session this launch registered (or it \
                 holds none); its row, if any, is left to the daemon's startup sweep"
            );
            return;
        }
    }
    match end {
        RegisteredRunEnd::Succeeded => {
            crate::detach::settle_launch_session(Some(&sessions), id, TerminalOutcome::Succeeded)
                .await;
        }
        RegisteredRunEnd::Interrupted => {
            crate::detach::settle_interrupted_launch_session(Some(&sessions), id).await;
        }
        RegisteredRunEnd::Failed => {
            crate::detach::settle_launch_session(Some(&sessions), id, TerminalOutcome::Failed)
                .await;
        }
    }
}

/// The first connector (an Extension with a `[connector_policy]`) of `set`.
fn first_connector(set: &[ResolvedExtension]) -> Option<&str> {
    set.iter()
        .find(|item| item.extra.manifest.connector_policy.is_some())
        .map(|item| item.extra.name())
}

/// The session `set`'s connectors run in, obtained before anything of the
/// launch is translated, written or injected
/// ([module docs](self)).
///
/// - `set` has no connector: `given` as it is (no session needed).
/// - `given` is a non-blank id: that session. The daemon is asked only when
///   `given_by_launcher` says this launch's launcher registered it (a
///   directory launch): it records on the session the catalog workspace that
///   enrolled `workspace` ([`match_launcher_session_to_workspace`]).
/// - Otherwise the daemon `route` names (asked for only now; the launch's is
///   [`local_daemon_route`]) registers a session in `workspace` for `agent`,
///   and its id is returned with the registration, which the caller holds for
///   the launch's lifetime. With no daemon answering, or a daemon that holds
///   no session afterwards, the launch is refused naming the first connector.
pub async fn connector_launch_session(
    set: &[ResolvedExtension],
    given: Option<&str>,
    given_by_launcher: bool,
    route: impl FnOnce() -> Result<SessionWriteRoute>,
    workspace: &Path,
    agent: AgentSoftware,
) -> Result<ConnectorLaunchSession> {
    let given = given.map(str::trim).filter(|id| !id.is_empty());
    let Some(connector) = first_connector(set) else {
        return Ok(ConnectorLaunchSession {
            id: given.map(str::to_string),
            registered: None,
        });
    };
    if let Some(id) = given {
        if given_by_launcher {
            match_launcher_session_to_workspace(connector, id, route, workspace).await?;
        }
        return Ok(ConnectorLaunchSession {
            id: Some(id.to_string()),
            registered: None,
        });
    }
    let id = uuid::Uuid::new_v4().to_string();
    let refuse = |why: String| -> anyhow::Error {
        anyhow::anyhow!(
            "refusing to launch: connector '{connector}' needs an Agent Harbor session (every \
             connector call belongs to one, and its gateway is given it as --session), and this \
             launch has no Agent Harbor session id (--session-id / AH_SESSION_ID). It asked the \
             local daemon to register a session in {workspace} and {why}. Nothing was \
             translated, written or injected",
            workspace = workspace.display()
        )
    };
    let route = route().map_err(|error| {
        refuse(format!(
            "could not name the local daemon to ask ({error:#})"
        ))
    })?;
    let route = &route;
    let descriptor = connector_session_descriptor(set, workspace, agent);
    // The daemon registers it in the catalog workspace that enrolled the
    // launch's checkout, whose policy the gateway then reads; an operation of
    // its own, which a daemon that cannot match answers `Unsupported`.
    let op = SessionOp::TryRegisterLaunchInCatalogWorkspace { descriptor };
    // Stop signals are handled from before the request: the registration
    // captures the workspace's Git baseline, and a signal in that window must
    // not end the launch by its default action with the row left `running`.
    // Once the daemon holds the row, the handling watches it (a signal that
    // arrived meanwhile included) and settles it on a stop
    // (`crate::session_priority::settle_unrecorded_launch_priority` does the
    // same for a row a launch registers for its priority).
    let pending = crate::agent::launch_wait::PendingStopSignals::install()
        .map_err(|error| {
            tracing::warn!(
                "could not handle stop signals before registering the connector session; one \
                 that arrives before the agent is spawned leaves its row to the daemon's \
                 startup sweep: {error}"
            );
        })
        .ok();
    let registration = match route.call(&id, &[], None, op).await {
        Err(Unavailable(why)) => {
            return Err(refuse(format!(
                "no daemon answered ({why}). Start the Agent Harbor daemon, or launch with \
                 --session-id naming a session it holds"
            )));
        }
        Ok(SessionWriteReply::Unsupported { message }) => {
            // A daemon of another database, or one that predates the match:
            // nothing registered, and no daemon that can register it answered.
            return Err(refuse(format!(
                "no daemon answered that can register it (the running daemon registered no \
                 session: {message}). Start a current Agent Harbor daemon, or launch with \
                 --session-id naming a session it holds"
            )));
        }
        Ok(reply) => reply,
    };
    // From here on the daemon may hold a row for `id`, so every refusal
    // settles it (dropped unlaunched: `failed`).
    let mut registered = RegisteredConnectorSession {
        route: route.clone(),
        id: id.clone(),
        stop_signals: None,
        settled: false,
    };
    match registration {
        SessionWriteReply::Done => {}
        SessionWriteReply::Failed { message } | SessionWriteReply::Unsupported { message } => {
            return Err(refuse(format!(
                "the daemon registered no session: {message}"
            )));
        }
        other => {
            return Err(refuse(format!(
                "the daemon registered no session: it answered {other:?}"
            )));
        }
    }
    // The registration is best-effort on the daemon's side; the launch needs
    // the daemon to hold the session `running` (§ "How the launch asks").
    match route.call(&id, &[], None, SessionOp::RunStatus).await {
        Ok(SessionWriteReply::Status {
            value: Some(status),
        }) if status == "running" => {}
        Ok(SessionWriteReply::Status {
            value: Some(status),
        }) => {
            return Err(refuse(format!(
                "the daemon registered no running session: it holds session '{id}' as \
                 '{status}' after registering it"
            )));
        }
        Ok(SessionWriteReply::Status { value: None }) => {
            return Err(refuse(format!(
                "the daemon registered no session: it holds no session '{id}' after \
                 registering it (its log names the write that failed)"
            )));
        }
        Ok(other) => {
            return Err(refuse(format!(
                "the daemon registered no session: asked for session '{id}', it answered \
                 {other:?}"
            )));
        }
        Err(Unavailable(why)) => {
            return Err(refuse(format!(
                "the daemon stopped answering after registering it ({why})"
            )));
        }
    }
    registered.stop_signals =
        pending.map(|pending| pending.watch(Some(registered.adopted_row_location())));
    tracing::info!(
        target: "ah::agent::extensions",
        session = %id,
        connector,
        workspace = %workspace.display(),
        "Registered a session with the local daemon for this launch's connectors"
    );
    Ok(ConnectorLaunchSession {
        id: Some(id),
        registered: Some(registered),
    })
}

/// Have the daemon record, on session `id` that this launch's launcher
/// registered (a recorded `ah <agent>` launch hands its `--no-record` child its
/// session; a detached launch its child), the catalog workspace that enrolled
/// the checkout `workspace` is in, so the session reads that workspace's
/// policy as a session this launch registered would
/// (`specs/Department-SaaS-Connectors.md` § "The workspace whose policy the
/// registered session reads"). Refused, naming `connector`, when no daemon
/// answers or the daemon records nothing (more than one workspace enrolled the
/// checkout, which it names, or it cannot perform the match).
async fn match_launcher_session_to_workspace(
    connector: &str,
    id: &str,
    route: impl FnOnce() -> Result<SessionWriteRoute>,
    workspace: &Path,
) -> Result<()> {
    let refuse = |why: String| -> anyhow::Error {
        anyhow::anyhow!(
            "refusing to launch: connector '{connector}' runs in session {id}, which this \
             launch's launcher registered, and the session reads the policy of the catalog \
             workspace that enrolled {workspace}; it asked the local daemon to match the \
             session to that workspace and {why}. Nothing was translated, written or injected",
            workspace = workspace.display()
        )
    };
    let route = route().map_err(|error| {
        refuse(format!(
            "could not name the local daemon to ask ({error:#})"
        ))
    })?;
    let op = SessionOp::RecordCatalogWorkspace {
        workspace_path: absolute_workspace(workspace),
    };
    match route.call(id, &[], None, op).await {
        Ok(SessionWriteReply::Done) => Ok(()),
        Ok(SessionWriteReply::Failed { message } | SessionWriteReply::Unsupported { message }) => {
            Err(refuse(format!("the daemon matched none: {message}")))
        }
        Ok(other) => Err(refuse(format!("the daemon answered {other:?}"))),
        Err(Unavailable(why)) => Err(refuse(format!("no daemon answered ({why})"))),
    }
}

/// The route to the local daemon that owns this host's session database
/// ([`ah_local_db::Database::default_daemon_path`]), the database the
/// daemon's REST server serves sessions from.
pub fn local_daemon_route() -> Result<SessionWriteRoute> {
    let database = ah_local_db::Database::default_daemon_path()?;
    Ok(SessionWriteRoute::for_database(&database))
}

/// What the registered session row records: a foreground launch of `agent`
/// in `workspace`, whose prompt names the connectors it was registered for.
fn connector_session_descriptor(
    set: &[ResolvedExtension],
    workspace: &Path,
    agent: AgentSoftware,
) -> LaunchWire {
    let connectors: Vec<&str> = set
        .iter()
        .filter(|item| item.extra.manifest.connector_policy.is_some())
        .map(|item| item.extra.name())
        .collect();
    LaunchWire {
        unit: CONNECTOR_SESSION_UNIT.to_string(),
        role: crate::detach::FOREGROUND_LAUNCH_ROLE.to_string(),
        worker_noun: "workers".to_string(),
        prompt: format!(
            "ah {CONNECTOR_SESSION_UNIT}: the session of connector(s) {}",
            connectors.join(", ")
        ),
        workspace_path: absolute_workspace(workspace),
        workspace_provider: None,
        // The connector session prepares no snapshot workspace, so it records
        // no continuous-snapshots decision (read as off).
        continuous_snapshots: None,
        agent: Some(agent),
        workers: Vec::new(),
        priority: Default::default(),
        origin_front_end: crate::origin_front_end::from_environment(),
        description: None,
        name: None,
        manager: None,
    }
}

/// `workspace` as an absolute path: the server holds a proposal only for a
/// session whose recorded workspace is an absolute directory.
fn absolute_workspace(workspace: &Path) -> PathBuf {
    std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    //! The daemon these tests talk to is the production control-socket
    //! handler (`ah_server::rpc::server::serve_daemon_control_socket`) with
    //! the production session writer (`DaemonSessionWriter`) over a real
    //! database file, advertised by a pid file the way the daemon writes its
    //! own. What is not the daemon's own process: its REST server, its
    //! startup sweep and its other services are not started, because the
    //! claim is which session write the launch makes and what it does with
    //! the answer; the `NullTaskManager` stands in for the task manager no
    //! session write touches. The daemon's error is a real one: a request
    //! for a database the daemon does not own, which its writer declines.
    //!
    //! The server whose policy the gateway reads is the crate's real
    //! `RestHarness` started over the daemon's own database file, so the
    //! policy is what the server resolves for the row the daemon wrote; the
    //! `TestTaskController` stands in for the task controller no policy read
    //! touches. The policy is read with the REST client call the gateway makes
    //! (`session_capability_policy`) and decided by the gateway's own copy
    //! (`PolicyCopy`). The workspace policy is seeded through the server's
    //! record store, as `ah-rest-server`'s `connector_proposals` tests do: the
    //! policy routes' person confirmation is not this claim.
    use super::*;
    use anyhow::bail;
    use std::sync::Arc;

    /// A connector `name` (read-only, with no MCP server) as a resolved
    /// Extension under `root`.
    fn connector(root: &Path, name: &str) -> ResolvedExtension {
        extension(
            root,
            name,
            &format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"x\"\n\
                 categories = [\"saas-connector\"]\n\n[connector_policy]\n\
                 department = \"finance\"\nallowed_egress_hosts = [\"api.{name}.example\"]\n\
                 read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\n\
                 forbidden_tools = [\"*\"]\n",
                tool = name.replace('-', "_"),
            ),
        )
    }

    fn extension(root: &Path, name: &str, manifest: &str) -> ResolvedExtension {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra.toml"), manifest).unwrap();
        let extra = ah_extensions::load_extension(&dir).expect("loads");
        ResolvedExtension {
            reference: name.to_string(),
            extra,
            dir,
        }
    }

    fn plain(root: &Path) -> ResolvedExtension {
        extension(
            root,
            "plain",
            "name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n",
        )
    }

    /// A daemon serving `owned` on a control socket in `dir`, advertised by
    /// the pid file it returns.
    async fn daemon(dir: &Path, owned: &Path) -> PathBuf {
        let socket = dir.join("control.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
        let writer = crate::daemon::session_writer::DaemonSessionWriter::new(owned);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
                let control_peer = ah_server::rpc::server::ControlPeer::new(peer, None)
                    .with_session_writer(Some(Arc::clone(&writer).into_control_writer()));
                tokio::spawn(async move {
                    let _ = ah_server::rpc::server::serve_daemon_control_socket(
                        Arc::new(ah_server::test_support::NullTaskManager),
                        stream,
                        None,
                        None,
                        None,
                        control_peer,
                        None,
                    )
                    .await;
                });
            }
        });
        let pid_file = dir.join("daemon.pid");
        std::fs::write(
            &pid_file,
            serde_json::json!({
                "pid": std::process::id(),
                "version": "test",
                "started_at": "2026-12-03T00:00:00Z",
                "control_sock": socket,
            })
            .to_string(),
        )
        .unwrap();
        pid_file
    }

    /// The session row `id` in `database`, read back as the server reads it.
    async fn session_row(database: &Path, id: &str) -> Option<ah_local_db::SessionRecord> {
        let pool = ah_local_db::connection::open_sqlite_read_only(database)
            .await
            .expect("open the daemon database");
        ah_local_db::SessionStore::new(&pool, &ah_local_db::TenantContext::default())
            .get(id)
            .await
            .expect("read the session row")
    }

    /// Item 1 and "A launch with no session id": a read-only connector, with
    /// no session id and no daemon answering, is refused, naming the
    /// connector and saying that no daemon answered.
    #[tokio::test]
    async fn a_read_only_connector_launch_without_a_session_and_without_a_daemon_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let set = vec![plain(dir.path()), connector(dir.path(), "ledger-read")];
        let route = SessionWriteRoute::new(
            &dir.path().join("daemon.sqlite"),
            dir.path().join("no-such-daemon.pid"),
        );
        for given in [None, Some(""), Some("  ")] {
            let err = connector_launch_session(
                &set,
                given,
                false,
                || Ok(route.clone()),
                dir.path(),
                AgentSoftware::Claude,
            )
            .await
            .expect_err("refused");
            let message = format!("{err:#}");
            assert!(
                message.contains("'ledger-read'")
                    && message.contains("no Agent Harbor session id")
                    && message.contains("no daemon answered"),
                "{given:?}: {message}"
            );
        }
        assert!(
            !dir.path().join("daemon.sqlite").exists(),
            "no database was written in the daemon's place"
        );
    }

    /// With a daemon, the launch registers a session the daemon's server
    /// holds (a `running` row with the launch's workspace), the gateway is
    /// given that id as `--session`, and the row is settled when the launch
    /// ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_a_daemon_the_launch_registers_a_session_and_the_gateway_gets_it() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid_file = daemon(dir.path(), &database).await;
        let route = SessionWriteRoute::new(&database, pid_file);
        let set = vec![connector(dir.path(), "ledger-read")];

        let mut session = connector_launch_session(
            &set,
            None,
            false,
            || Ok(route.clone()),
            &workspace,
            AgentSoftware::Claude,
        )
        .await
        .expect("the daemon registers a session");
        let id = session.id().expect("a session id").to_string();
        let registration = session.take_registration().expect("registered by this launch");
        assert_eq!(registration.id(), id);

        let row = session_row(&database, &id).await.expect("the server holds the session");
        assert_eq!(row.status, "running");
        assert_eq!(
            row.workspace_path.as_deref(),
            Some(workspace.to_string_lossy().as_ref()),
            "the session's workspace is the launch's"
        );

        // The gateway gets it.
        let mut servers = vec![ah_domain_types::McpServerConfig {
            name: "ledger".to_string(),
            transport_type: ah_domain_types::McpTransportType::Stdio,
            command: Some("ledger-server".to_string()),
            args: None,
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];
        ah_extensions::gateway_launch::wrap_connector_servers(
            &mut servers,
            &[("ledger-read".to_string(), vec!["ledger".to_string()])],
            Path::new("/opt/ah"),
            session.id(),
            ah_config_types::session_trust::ThirdPartyGrantPresence::Absent,
        )
        .expect("wrapped");
        let args = servers[0].args.clone().unwrap_or_default();
        assert!(
            args.windows(2).any(|pair| pair == ["--session", id.as_str()]),
            "{args:?}"
        );

        // A launch refused after the registration drops it unlaunched: the
        // session ends `failed`.
        drop(registration);
        let row = session_row(&database, &id).await.expect("still recorded");
        assert_eq!(
            row.status, "failed",
            "a refused launch's session ends failed"
        );
    }

    /// The daemon answers, and registers no session: the launch is refused,
    /// naming the connector and the daemon's error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_daemon_that_registers_no_session_refuses_the_launch_naming_its_error() {
        let dir = tempfile::tempdir().unwrap();
        // The daemon owns another database than the one the launch names, so
        // its writer declines the registration.
        let pid_file = daemon(dir.path(), &dir.path().join("owned.sqlite")).await;
        let route = SessionWriteRoute::new(&dir.path().join("daemon.sqlite"), pid_file);
        let set = vec![connector(dir.path(), "ledger-read")];
        let err = connector_launch_session(
            &set,
            None,
            false,
            || Ok(route.clone()),
            dir.path(),
            AgentSoftware::Claude,
        )
        .await
        .expect_err("refused");
        let message = format!("{err:#}");
        // A daemon that does not serve the registration (here: one of
        // another database) answers it unsupported, and the launch is refused
        // as when no daemon answers, naming the daemon's answer.
        assert!(
            message.contains("'ledger-read'")
                && message.contains("no daemon answered")
                && message.contains("this daemon owns"),
            "{message}"
        );
    }

    /// A launch given a session id, and a launch without a connector, ask the
    /// daemon nothing: the route to it is never even named.
    #[tokio::test]
    async fn a_given_session_or_a_set_without_a_connector_asks_the_daemon_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let connectors = vec![connector(dir.path(), "ledger-read")];
        let mut given = connector_launch_session(
            &connectors,
            Some(" session-9 "),
            false,
            || -> Result<SessionWriteRoute> { bail!("the daemon is not asked") },
            dir.path(),
            AgentSoftware::Claude,
        )
        .await
        .expect("the given session");
        assert_eq!(given.id(), Some("session-9"));
        assert!(given.take_registration().is_none());

        let none = connector_launch_session(
            &[plain(dir.path())],
            None,
            false,
            || -> Result<SessionWriteRoute> { bail!("the daemon is not asked") },
            dir.path(),
            AgentSoftware::Claude,
        )
        .await
        .expect("no connector, no session needed");
        assert_eq!(none.id(), None);
    }

    /// Enroll workspace `uid` in the daemon's catalog (`database`), as `ah
    /// workspace enroll` records an offline enrollment, and mark the checkout
    /// `root` with its identity.
    async fn enroll(database: &Path, root: &Path, name: &str) -> String {
        let uid = ah_core::workspace::WorkspaceUid::generate();
        std::fs::create_dir_all(root).unwrap();
        ah_core::workspace::write_workspace_config(
            root,
            &ah_core::workspace::WorkspaceConfig {
                id: Some(uid.clone()),
                ..ah_core::workspace::WorkspaceConfig::default()
            },
        )
        .expect("the .ah-workspace marker");
        let db = ah_local_db::Database::open_sqlite_path(database, &Default::default())
            .await
            .expect("the daemon database");
        let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await.unwrap();
        let source = ah_local_db::AcceptedSource {
            kind: ah_local_db::SourceKind::DbOnly,
            repository: None,
            path: None,
            revision: None,
            materializer: None,
        };
        let outcome = ah_local_db::WorkspaceCatalog::enroll(
            tx.as_mut(),
            ah_local_db::DEFAULT_TENANT_ID,
            None,
            uid.as_str(),
            ah_local_db::Enrollment {
                name,
                source: &source,
                principal: "local:test",
                state: ah_local_db::EnrollmentState::Provisional,
            },
        )
        .await
        .expect("enrolled");
        assert!(
            matches!(outcome, ah_local_db::EnrollOutcome::Enrolled { .. }),
            "{outcome:?}"
        );
        tx.commit().await.unwrap();
        uid.as_str().to_string()
    }

    /// Record workspace `uid`'s capability policy at `revision` under the
    /// `approve-all` preset (every operation waits for a person), as the
    /// policy route records it.
    async fn hold_everything_in(database: &Path, uid: &str, revision: u64) {
        let db = ah_local_db::Database::open_sqlite_path(database, &Default::default())
            .await
            .expect("the daemon database");
        let document = ah_rest_api_contract::CapabilityPolicyDocument {
            scope: ah_rest_api_contract::PolicyScope::Workspace,
            workspace: Some(uid.to_string()),
            revision,
            policy: ah_rest_api_contract::CapabilityPolicyBody {
                preset: ah_rest_api_contract::Preset::ApproveAll,
                ..Default::default()
            },
            uses: Default::default(),
            audit: Vec::new(),
            admitted_upgraded: true,
        };
        ah_local_db::LoginRequestStore::new(&db, &ah_local_db::TenantContext::default())
            .create_approval(&ah_local_db::CreateApprovalRequestParams {
                kind: ah_local_db::RequestKind::CapabilityPolicy,
                task_id: None,
                session_id: None,
                owner: Some("operator".to_string()),
                approval: serde_json::to_value(&document).expect("a policy document"),
                expires_at: None,
            })
            .await
            .expect("the policy record");
    }

    /// The session rows of `database`.
    async fn session_ids(database: &Path) -> Vec<String> {
        let pool = ah_local_db::connection::open_sqlite_read_only(database)
            .await
            .expect("open the daemon database");
        sqlx::query_scalar::<_, String>("SELECT id FROM sessions")
            .fetch_all(&pool)
            .await
            .expect("list the sessions")
    }

    /// A launch with connector `ledger-read` and no session id, in
    /// `workspace`, through the daemon advertised by `pid_file`.
    async fn launch_in(
        dir: &Path,
        database: &Path,
        pid_file: &Path,
        workspace: &Path,
    ) -> Result<ConnectorLaunchSession> {
        let route = SessionWriteRoute::new(database, pid_file.to_path_buf());
        connector_launch_session(
            &[connector(dir, "ledger-read")],
            None,
            false,
            || Ok(route.clone()),
            workspace,
            AgentSoftware::Claude,
        )
        .await
    }

    /// § "The workspace whose policy the registered session reads": a launch
    /// in a checkout workspace W enrolled registers its session in W, and the
    /// gateway, reading the session's policy as it does, gets W's: under W's
    /// policy a read waits for a person. A launch in a directory no workspace
    /// enrolled registers a session in none, whose policy is the tenant
    /// default, under which the same read runs unattended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_launch_in_a_checkout_a_workspace_enrolled_registers_its_session_there_and_the_gateway_reads_that_policy()
     {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let checkout = dir.path().join("finance");
        let elsewhere = dir.path().join("scratch");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let finance = enroll(&database, &checkout, "finance").await;
        hold_everything_in(&database, &finance, 7).await;
        let pid_file = daemon(dir.path(), &database).await;

        let mut held = launch_in(dir.path(), &database, &pid_file, &checkout)
            .await
            .expect("the daemon registers a session in the workspace");
        let mut unheld = launch_in(dir.path(), &database, &pid_file, &elsewhere)
            .await
            .expect("the daemon registers a session in no workspace");
        let held_id = held.id().expect("an id").to_string();
        let unheld_id = unheld.id().expect("an id").to_string();

        // The server's own view of each session's workspace.
        let db = Arc::new(
            ah_local_db::Database::open_sqlite_path(&database, &Default::default())
                .await
                .expect("the daemon database"),
        );
        let scope = |id: String| {
            let db = Arc::clone(&db);
            async move {
                ah_rest_server::config::session_config_scope(
                    &db,
                    ah_local_db::DEFAULT_TENANT_ID,
                    &id,
                )
                .await
                .expect("read the session's scope")
                .expect("the session exists")
                .workspace_uid
            }
        };
        assert_eq!(
            scope(held_id.clone()).await.as_deref(),
            Some(finance.as_str())
        );
        assert_eq!(
            scope(unheld_id.clone()).await,
            None,
            "no workspace: the tenant default"
        );

        // What the gateway reads, from the server over the daemon's database.
        let server = ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config_and_database(
            Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                api_key: None,
                acp: ah_rest_server::config::AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().unwrap(),
                    ..ah_rest_server::config::AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            },
            Arc::clone(&db),
        )
        .await;
        let client = ah_rest_client::client::RestClient::from_url(
            &server.rest_url,
            ah_rest_client::AuthConfig::default(),
        )
        .expect("a client");
        let policy =
            client.session_capability_policy(&held_id).await.expect("the session's policy");
        assert_eq!(
            policy.workspace.as_deref(),
            Some(finance.as_str()),
            "{policy:?}"
        );
        let read = policy
            .operations
            .iter()
            .find(|op| {
                op.tier.as_deref() == Some(crate::extensions::gateway_policy::READ_ONLY_TIER)
            })
            .cloned()
            .expect("a connector read in the policy");
        let copy = crate::extensions::gateway_policy::PolicyCopy::from_effective(&policy);
        assert_eq!(
            copy.effect(
                &read.capability,
                crate::extensions::gateway_policy::READ_ONLY_TIER
            )
            .map(|effect| effect.effect),
            Some(ah_rest_api_contract::Effect::Approval),
            "the gateway holds the read: {read:?}"
        );
        let default = client
            .session_capability_policy(&unheld_id)
            .await
            .expect("the session's policy");
        assert_eq!(default.workspace, None, "{default:?}");
        let copy = crate::extensions::gateway_policy::PolicyCopy::from_effective(&default);
        assert_ne!(
            copy.effect(
                &read.capability,
                crate::extensions::gateway_policy::READ_ONLY_TIER
            )
            .map(|effect| effect.effect),
            Some(ah_rest_api_contract::Effect::Approval),
            "the tenant default does not hold it"
        );
        server.shutdown();
        drop(held.take_registration());
        drop(unheld.take_registration());
    }

    /// A launch in a checkout two catalog workspaces enrolled (a member
    /// repository enrolled on its own, inside an enrolled multi-repository
    /// workspace) is refused, naming the connector and both workspaces, and
    /// the daemon registers no session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_launch_in_a_checkout_two_workspaces_enrolled_is_refused_naming_both() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let outer = dir.path().join("department");
        let member = outer.join("ledger");
        let department = enroll(&database, &outer, "department").await;
        let ledger = enroll(&database, &member, "ledger").await;
        let pid_file = daemon(dir.path(), &database).await;

        let err = launch_in(dir.path(), &database, &pid_file, &member).await.expect_err("refused");
        let message = format!("{err:#}");
        assert!(
            message.contains("'ledger-read'")
                && message.contains(&department)
                && message.contains(&ledger)
                && message.contains("more than one catalog workspace"),
            "{message}"
        );
        assert!(
            session_ids(&database).await.is_empty(),
            "no session was registered"
        );
    }

    /// § "The agent runs in the registered session": the launch hands the
    /// registered id to the agent as its `AH_SESSION_ID`, the same id each
    /// gateway is given as `--session`; the run is that one session row; and
    /// the launch settles that row with the agent's end. An agent that exits
    /// unsuccessfully leaves it `interrupted`, as every launch reads such an
    /// end (`specs/Session-Activity-States.md` § "How an execution ends",
    /// decision 2); one the launch never got to leaves it `failed`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agent_runs_in_the_registered_session_and_its_end_settles_it() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: crate::agent::start::AgentStartArgs,
        }
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid_file = daemon(dir.path(), &database).await;

        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut servers = vec![ah_domain_types::McpServerConfig {
            name: "ledger".to_string(),
            transport_type: ah_domain_types::McpTransportType::Stdio,
            command: Some("ledger-server".to_string()),
            args: None,
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];
        ah_extensions::gateway_launch::wrap_connector_servers(
            &mut servers,
            &[("ledger-read".to_string(), vec!["ledger".to_string()])],
            Path::new("/opt/ah"),
            session.id(),
            ah_config_types::session_trust::ThirdPartyGrantPresence::Absent,
        )
        .expect("wrapped");
        let gateway_args = servers[0].args.clone().unwrap_or_default();
        let gateway_session = gateway_args
            .windows(2)
            .find(|pair| pair[0] == "--session")
            .map(|pair| pair[1].clone())
            .expect("the gateway is given a session");

        let mut args = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "say hi",
            "--non-interactive",
        ])
        .args;
        args.session_id = None;
        let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
        config.env_vars.push((
            "AH_SESSION_ID".to_string(),
            "an-enclosing-session".to_string(),
        ));
        let registration = session.take_registration().expect("registered by this launch");
        let held = args.run_agent_in_registered_session(registration, &mut config);

        let agent_session: Vec<&str> = config
            .env_vars
            .iter()
            .filter(|(key, _)| key == "AH_SESSION_ID")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(agent_session, [id.as_str()], "the agent's AH_SESSION_ID");
        assert_eq!(gateway_session, id, "the gateway's --session");
        assert_eq!(args.session_id.as_deref(), Some(id.as_str()));
        let location = args.adopted_session_row.clone().expect("the launch settles the row");
        assert_eq!(location.session_id, id);
        assert_eq!(location.database_path, database);
        // A stop signal before the agent is spawned settles the row too.
        #[cfg(unix)]
        assert!(
            location.stop_signals().is_some(),
            "the row has stop-signal handling from its registration"
        );
        assert_eq!(
            session_ids(&database).await,
            std::slice::from_ref(&id),
            "the run is one session"
        );
        // The session's notification readers bind to it: the launch binds
        // them after it ran the agent in the session (`AgentStartArgs::run`,
        // `register_connector_session` before `bind_launch_session`).
        let binding = args
            .bind_launch_session(&config, Ok(database.clone()), "default")
            .expect("a hook binding");
        assert_eq!(
            binding.session_id(),
            id,
            "the hook is bound to the registered session"
        );

        // The agent exits unsuccessfully: the wait settles the row with that
        // end, through the daemon, and the handle, dropped after it, writes
        // nothing over it.
        crate::session_priority::settle_adopted_session_row(
            &location,
            crate::session_priority::AdoptedRunEnd::Interrupted,
        )
        .await;
        drop(held);
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(row.status, "interrupted", "the agent's end");

        // A launch that fails before its agent ends: the handle settles it.
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut args = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "say hi",
            "--non-interactive",
        ])
        .args;
        args.session_id = None;
        let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
        let held = args.run_agent_in_registered_session(
            session.take_registration().expect("registered"),
            &mut config,
        );
        drop(held);
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(
            row.status, "failed",
            "the agent never ended: the launch failed"
        );
    }

    /// "The launch settles the row through the same daemon": with no daemon
    /// answering when the launch ends, its row is left `running` for the
    /// daemon's startup sweep, and the launch never writes it itself, both
    /// when the launch's result settles it and when its handle's `Drop` does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_no_daemon_at_the_end_the_row_is_left_to_the_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid_file = daemon(dir.path(), &database).await;
        let gone = || SessionWriteRoute::new(&database, dir.path().join("gone.pid"));

        // Settled from the launch's result.
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut registration = session.take_registration().expect("registered");
        // The daemon is gone by the time the launch ends.
        registration.route = gone();
        let settlement = RunSettlement::default();
        settlement.hold(registration);
        settlement.settle(&Ok::<(), anyhow::Error>(())).await;
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(row.status, "running", "left to the daemon's startup sweep");

        // Settled by the handle's own `Drop`, the backstop.
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut registration = session.take_registration().expect("registered");
        registration.route = gone();
        drop(registration);
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(row.status, "running", "left to the daemon's startup sweep");
    }

    /// The parsed arguments of `ah agent start --agent claude --prompt ...`.
    fn start_args() -> crate::agent::start::AgentStartArgs {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: crate::agent::start::AgentStartArgs,
        }
        let mut args = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "say hi",
            "--non-interactive",
        ])
        .args;
        args.session_id = None;
        args
    }

    /// The launch settles the session it registered from its result, in the
    /// one place `AgentStartArgs::run` does ([`RunSettlement`]), whatever arm
    /// ran the agent: a launch that returns successfully leaves it
    /// `completed`; one that fails after its agent started (an observed
    /// non-zero exit) `interrupted`, as every launch reads such an end
    /// (`specs/Session-Activity-States.md` § "How an execution ends",
    /// decision 2); one that fails before its agent started `failed`. A row
    /// an arm already settled (a wait that saw the agent end) keeps its end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_launch_settles_its_registered_session_from_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid_file = daemon(dir.path(), &database).await;

        let cases: [(bool, Result<(), String>, &str); 3] = [
            (true, Ok(()), "completed"),
            (
                true,
                Err("the agent exited with code 3".to_string()),
                "interrupted",
            ),
            (
                false,
                Err("the sandbox could not start".to_string()),
                "failed",
            ),
        ];
        for (started, result, expected) in cases {
            let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
                .await
                .expect("registered");
            let id = session.id().expect("an id").to_string();
            let mut args = start_args();
            let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
            let settlement = RunSettlement::default();
            settlement.hold(args.run_agent_in_registered_session(
                session.take_registration().expect("registered"),
                &mut config,
            ));
            // The launch's own handoff to its agent says it started.
            let mut preparation = crate::session_settle::LaunchPreparation::new(None, None)
                .raising_at_handoff(settlement.agent_started_flag());
            if started {
                preparation.handoff();
            }
            let result = result.map_err(|why| anyhow::anyhow!(why));
            settlement.settle(&result).await;
            let row = session_row(&database, &id).await.expect("recorded");
            assert_eq!(row.status, expected, "started={started} result={result:?}");
        }

        // An arm that waited for its agent settled the row already: the
        // launch's result does not write over it.
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut args = start_args();
        let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
        let settlement = RunSettlement::default();
        settlement.hold(args.run_agent_in_registered_session(
            session.take_registration().expect("registered"),
            &mut config,
        ));
        let location = args.adopted_session_row.clone().expect("the row's location");
        crate::session_priority::settle_adopted_session_row(
            &location,
            crate::session_priority::AdoptedRunEnd::Interrupted,
        )
        .await;
        settlement.settle(&Ok::<(), anyhow::Error>(())).await;
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(row.status, "interrupted", "the wait's end is kept");

        // An operator's stop in progress (`stopping`) is settled, not
        // skipped: an agent that the stop ended (the launch failed after it
        // started) finishes it as `stopped`
        // (`crate::detach::settle_interrupted_launch_session`).
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let mut args = start_args();
        let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
        let settlement = RunSettlement::default();
        settlement.hold(args.run_agent_in_registered_session(
            session.take_registration().expect("registered"),
            &mut config,
        ));
        let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
            .await
            .expect("the daemon database");
        sqlx::query("UPDATE sessions SET status = 'stopping' WHERE id = ?")
            .bind(&id)
            .execute(db.pool())
            .await
            .expect("an operator's stop in progress");
        let mut preparation = crate::session_settle::LaunchPreparation::new(None, None)
            .raising_at_handoff(settlement.agent_started_flag());
        preparation.handoff();
        settlement
            .settle(&Err::<(), anyhow::Error>(anyhow::anyhow!(
                "the agent was stopped"
            )))
            .await;
        let row = session_row(&database, &id).await.expect("recorded");
        assert_eq!(row.status, "stopped", "the operator's stop is finished");
    }

    /// The daemon records a session's catalog workspace once, when it
    /// registers the session: a later request to match it (to another
    /// checkout's workspace) is refused and moves nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_already_in_a_workspace_is_not_moved_to_another() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let finance = dir.path().join("finance");
        let legal = dir.path().join("legal");
        let finance_uid = enroll(&database, &finance, "finance").await;
        let legal_uid = enroll(&database, &legal, "legal").await;
        let pid_file = daemon(dir.path(), &database).await;
        let route = SessionWriteRoute::new(&database, pid_file.clone());

        let mut session = launch_in(dir.path(), &database, &pid_file, &finance)
            .await
            .expect("registered in finance");
        let id = session.id().expect("an id").to_string();
        let reply = route
            .call(
                &id,
                &[],
                None,
                SessionOp::RecordCatalogWorkspace {
                    workspace_path: legal.clone(),
                },
            )
            .await
            .expect("the daemon answers");
        match reply {
            SessionWriteReply::Failed { message } => {
                assert!(message.contains("never re-pointed"), "{message}");
            }
            other => panic!("the daemon moved the session: {other:?}"),
        }
        let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
            .await
            .expect("the daemon database");
        let scope =
            ah_rest_server::config::session_config_scope(&db, ah_local_db::DEFAULT_TENANT_ID, &id)
                .await
                .expect("read the session's scope")
                .expect("the session exists");
        assert_eq!(scope.workspace_uid.as_deref(), Some(finance_uid.as_str()));
        assert_ne!(scope.workspace_uid.as_deref(), Some(legal_uid.as_str()));
        drop(session.take_registration());
    }

    /// A recorded launch (`ah <agent>`) registers its session itself and hands
    /// it to its `--no-record` child, whose connectors run in it. The session
    /// reads the policy of the catalog workspace that enrolled the checkout
    /// all the same: the child has the daemon record that workspace on it.
    /// Two workspaces refuse the launch, naming the connector and both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_the_launcher_registered_is_matched_to_the_workspace_that_enrolled_the_checkout()
     {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let outer = dir.path().join("department");
        let member = outer.join("ledger");
        let department = enroll(&database, &outer, "department").await;
        let pid_file = daemon(dir.path(), &database).await;
        let route = SessionWriteRoute::new(&database, pid_file.clone());
        let set = vec![connector(dir.path(), "ledger-read")];

        // The recorder's registration: an ordinary launch row, no match.
        let recorded = |workspace: PathBuf| {
            let route = route.clone();
            let set = set.clone();
            async move {
                let id = uuid::Uuid::new_v4().to_string();
                let descriptor =
                    connector_session_descriptor(&set, &workspace, AgentSoftware::Claude);
                let reply = route
                    .call(&id, &[], None, SessionOp::TryRegisterLaunch { descriptor })
                    .await
                    .expect("the daemon answers");
                assert!(matches!(reply, SessionWriteReply::Done), "{reply:?}");
                id
            }
        };
        std::fs::create_dir_all(&member).unwrap();
        let id = recorded(member.clone()).await;
        let session = connector_launch_session(
            &set,
            Some(&id),
            true,
            || Ok(route.clone()),
            &member,
            AgentSoftware::Claude,
        )
        .await
        .expect("matched");
        assert_eq!(session.id(), Some(id.as_str()), "the launcher's session");
        let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
            .await
            .expect("the daemon database");
        let scope =
            ah_rest_server::config::session_config_scope(&db, ah_local_db::DEFAULT_TENANT_ID, &id)
                .await
                .expect("read the session's scope")
                .expect("the session exists");
        assert_eq!(scope.workspace_uid.as_deref(), Some(department.as_str()));

        // The member repository is enrolled on its own too.
        let ledger = enroll(&database, &member, "ledger").await;
        let id = recorded(member.clone()).await;
        let err = connector_launch_session(
            &set,
            Some(&id),
            true,
            || Ok(route.clone()),
            &member,
            AgentSoftware::Claude,
        )
        .await
        .expect_err("refused");
        let message = format!("{err:#}");
        assert!(
            message.contains("'ledger-read'")
                && message.contains(&department)
                && message.contains(&ledger),
            "{message}"
        );
    }

    /// After its result settled the session (`completed`), the launch has
    /// released the row's stop-signal handling and given the signals back
    /// their default action: the watcher that would settle the row `stopped`
    /// is gone, so no late signal writes over the agent's end (a SIGTERM now
    /// ends the process by its default action, as without the handling), and
    /// the signals are not left ignored for the rest of the process.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_settlement_releases_the_stop_signal_handling_after_writing_the_end() {
        assert_eq!(disposition_of(libc::SIGTERM), libc::SIG_DFL);
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let pid_file = daemon(dir.path(), &database).await;
        let mut session = launch_in(dir.path(), &database, &pid_file, &workspace)
            .await
            .expect("registered");
        let id = session.id().expect("an id").to_string();
        let registration = session.take_registration().expect("registered");
        assert!(
            registration.stop_signals().is_some(),
            "watched since the registration"
        );
        assert_ne!(
            disposition_of(libc::SIGTERM),
            libc::SIG_DFL,
            "the handling intercepts SIGTERM before the agent runs"
        );
        let mut args = start_args();
        let mut config = ah_agents::AgentLaunchConfig::new(&workspace);
        let settlement = RunSettlement::default();
        settlement.hold(args.run_agent_in_registered_session(registration, &mut config));
        settlement.settle(&Ok::<(), anyhow::Error>(())).await;
        assert_eq!(
            session_row(&database, &id).await.expect("recorded").status,
            "completed"
        );
        assert_eq!(
            disposition_of(libc::SIGTERM),
            libc::SIG_DFL,
            "the handling is released and SIGTERM has its default action back"
        );
    }

    /// Two requests to record a session's catalog workspace at once: one
    /// records it, the other is refused, and the session runs for that one
    /// workspace. The record is one conditional update, not a check and a
    /// write.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_records_at_once_record_the_workspace_once() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let checkout = dir.path().join("finance");
        let finance = enroll(&database, &checkout, "finance").await;
        let pid_file = daemon(dir.path(), &database).await;
        let route = SessionWriteRoute::new(&database, pid_file.clone());
        let set = vec![connector(dir.path(), "ledger-read")];

        // A row registered as a recorder registers it: no workspace yet.
        let id = uuid::Uuid::new_v4().to_string();
        let descriptor = connector_session_descriptor(&set, &checkout, AgentSoftware::Claude);
        let reply = route
            .call(&id, &[], None, SessionOp::TryRegisterLaunch { descriptor })
            .await
            .expect("the daemon answers");
        assert!(matches!(reply, SessionWriteReply::Done), "{reply:?}");

        let record = || {
            let route = route.clone();
            let id = id.clone();
            let checkout = checkout.clone();
            tokio::spawn(async move {
                route
                    .call(
                        &id,
                        &[],
                        None,
                        SessionOp::RecordCatalogWorkspace {
                            workspace_path: checkout,
                        },
                    )
                    .await
                    .expect("the daemon answers")
            })
        };
        let (first, second) = tokio::join!(record(), record());
        let replies = [first.expect("joined"), second.expect("joined")];
        let recorded =
            replies.iter().filter(|reply| matches!(reply, SessionWriteReply::Done)).count();
        assert_eq!(recorded, 1, "exactly one records it: {replies:?}");
        assert!(
            replies.iter().any(|reply| matches!(
                reply,
                SessionWriteReply::Failed { message } if message.contains("never re-pointed")
            )),
            "{replies:?}"
        );
        let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
            .await
            .expect("the daemon database");
        let scope =
            ah_rest_server::config::session_config_scope(&db, ah_local_db::DEFAULT_TENANT_ID, &id)
                .await
                .expect("read the session's scope")
                .expect("the session exists");
        assert_eq!(scope.workspace_uid.as_deref(), Some(finance.as_str()));
    }

    /// When the launch hands execution to its agent, it releases the
    /// stop-signal handling of the row it registered: each stop signal gets
    /// back the disposition it had before the handling was installed (the
    /// default action, which `signal-hook-registry` does not restore by
    /// itself), so the launcher responds to one as it did without that
    /// handling, rather than swallow it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn releasing_the_stop_signal_handling_restores_the_prior_dispositions() {
        let disposition = |signal: libc::c_int| {
            // SAFETY: a null new action only queries the current one.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                assert_eq!(libc::sigaction(signal, std::ptr::null(), &mut current), 0);
                current.sa_sigaction
            }
        };
        // SIGINT and SIGHUP inherited as ignored (a background job's, a
        // `nohup`'s): the handling leaves them ignored, and so does the
        // release; SIGTERM has its default action, which the release restores.
        // SAFETY: sets this test process's dispositions.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
        let signals = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
        let before: Vec<_> = signals.iter().map(|signal| disposition(*signal)).collect();
        assert_eq!(
            before,
            [libc::SIG_DFL, libc::SIG_IGN, libc::SIG_IGN],
            "SIGTERM has its default action here, SIGINT and SIGHUP are ignored"
        );

        let pending =
            crate::agent::launch_wait::PendingStopSignals::install().expect("the handling");
        assert_ne!(
            disposition(libc::SIGTERM),
            libc::SIG_DFL,
            "the handling intercepts it"
        );
        let mut args = start_args();
        args.launch_stop_signals = Some(pending.watch(None));
        args.release_launch_stop_signals(true).await;

        let after: Vec<_> = signals.iter().map(|signal| disposition(*signal)).collect();
        assert_eq!(
            after, before,
            "each stop signal has its prior disposition back"
        );
    }

    /// The current disposition of `signal` in this process.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn disposition_of(signal: libc::c_int) -> libc::sighandler_t {
        // SAFETY: a null new action only queries the current one.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(signal, std::ptr::null(), &mut current), 0);
            current.sa_sigaction
        }
    }

    /// The contract of a release without restoring the dispositions (the ACP
    /// and macOS Seatbelt arms): a forwarder that registers through
    /// `signal-hook-registry` afterwards (`signal_hook::iterator::Signals`, as
    /// the Seatbelt stand-in's does) receives the signals.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_later_signal_hook_forwarder_receives_signals_after_a_release_without_restore() {
        let pending =
            crate::agent::launch_wait::PendingStopSignals::install().expect("the handling");
        let mut args = start_args();
        args.launch_stop_signals = Some(pending.watch(None));
        args.release_launch_stop_signals(false).await;

        let mut forwarder =
            signal_hook::iterator::Signals::new([libc::SIGTERM]).expect("the forwarder");
        // SAFETY: sends a signal to this process, which the forwarder handles.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        while received.is_empty() && std::time::Instant::now() < deadline {
            received.extend(forwarder.pending());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(received, [libc::SIGTERM], "the forwarder receives SIGTERM");
    }

    /// The hazard of a release that restores the dispositions, which is why
    /// the arms whose own handling registers through `signal-hook-registry`
    /// afterwards release without it: the registry installs its handler only
    /// when it first registers a signal, so a forwarder registered after the
    /// restore leaves the default action in place, and would never receive a
    /// signal (the launcher would die by it instead; not raised here, as it
    /// would end this test).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_later_signal_hook_forwarder_is_inert_after_a_release_with_restore() {
        assert_eq!(disposition_of(libc::SIGTERM), libc::SIG_DFL);
        let pending =
            crate::agent::launch_wait::PendingStopSignals::install().expect("the handling");
        let mut args = start_args();
        args.launch_stop_signals = Some(pending.watch(None));
        args.release_launch_stop_signals(true).await;
        assert_eq!(disposition_of(libc::SIGTERM), libc::SIG_DFL, "restored");

        let _forwarder =
            signal_hook::iterator::Signals::new([libc::SIGTERM]).expect("the forwarder");
        assert_eq!(
            disposition_of(libc::SIGTERM),
            libc::SIG_DFL,
            "the forwarder's registration installs no handler: it would receive nothing"
        );
    }
}
