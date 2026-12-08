// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of `--priority`, the user-set priority of the sessions a command
//! creates (`specs/Inbox-Prioritization.md`, Session Priority → Surfaces).
//!
//! The flag participates in the standard precedence chain
//! (`specs/Configuration.md`): `--priority`, then `AH_PRIORITY`, then the
//! repo-user, repo, user and system `[inbox] default-priority`. Like every
//! precedence-participating flag it is an `Option` with **no clap default**,
//! and the default (`normal`) is applied here, after the layers merge.
//!
//! The two non-flag surfaces arrive through the merged configuration: the
//! environment layer turns `AH_PRIORITY` into the top-level key `priority`,
//! and the files carry `inbox.default-priority`. The resolver reads them from
//! the provenance rather than from the merged document because it must say
//! *which layer* holds an invalid value, and the merged document has already
//! forgotten that. `inbox.default-priority` is a plain string in the schema
//! (`ah_config_types::inbox::InboxConfig`), so a misspelled level reaches this
//! resolver instead of silently dropping its whole file.

use crate::layered_setting::LayeredSetting;
use ah_domain_types::SessionPriority;
use anyhow::Result;
use config_core::provenance::Provenance;
use std::path::{Path, PathBuf};

/// The environment variable that sets the priority below `--priority`.
pub const PRIORITY_ENV_VAR: &str = "AH_PRIORITY";

/// The configuration key every file layer spells the default with.
pub const DEFAULT_PRIORITY_KEY: &str = "inbox.default-priority";

/// The merged-document key the environment layer produces for
/// [`PRIORITY_ENV_VAR`] (`AH_` stripped, kebab-cased).
const ENV_PRIORITY_KEY: &str = "priority";

/// A resolved level and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPriority {
    /// The level the session is created at.
    pub level: SessionPriority,
    /// The layer that chose it, as a user would look for it (`--priority`,
    /// `the AH_PRIORITY environment variable`, `the repo configuration layer`,
    /// …), or `None` when no layer set one and the level is the default.
    ///
    /// Kept so that a launch which has nowhere to store the level can say
    /// **which** setting it is ignoring, rather than only that it ignores one.
    pub source: Option<String>,
}

/// Resolve the priority of a session the current command creates.
///
/// `flag` is `--priority` as clap parsed it (clap has already refused an
/// unknown level there). Every layer that set a value is validated, including
/// the ones a higher layer overrides: a broken configuration is reported when
/// it is first read, not on the day the higher layer is removed.
pub fn resolve_session_priority(
    flag: Option<SessionPriority>,
    provenance: &Provenance,
) -> Result<SessionPriority> {
    resolve_session_priority_with_source(flag, provenance).map(|resolved| resolved.level)
}

/// [`resolve_session_priority`], also naming the layer that chose the level.
pub fn resolve_session_priority_with_source(
    flag: Option<SessionPriority>,
    provenance: &Provenance,
) -> Result<ResolvedPriority> {
    // Resolved even under the flag, so an invalid layer is still reported.
    let layered = PRIORITY_SETTING.effective::<SessionPriority>(provenance)?;
    let chosen = match flag {
        Some(level) => Some((level, FLAG_LABEL.to_string())),
        None => layered.map(|(scope, level)| (level, PRIORITY_SETTING.layer_label(scope))),
    };
    Ok(match chosen {
        Some((level, source)) => ResolvedPriority {
            level,
            source: Some(source),
        },
        None => ResolvedPriority {
            level: SessionPriority::default(),
            source: None,
        },
    })
}

/// [`resolve_session_priority`] against a loaded configuration.
pub fn resolve_session_priority_from_config(
    flag: Option<SessionPriority>,
    config: &crate::config::ConfigResult,
) -> Result<SessionPriority> {
    resolve_session_priority(flag, &config.provenance)
}

/// [`resolve_session_priority_with_source`] against a loaded configuration.
pub fn resolve_session_priority_with_source_from_config(
    flag: Option<SessionPriority>,
    config: &crate::config::ConfigResult,
) -> Result<ResolvedPriority> {
    resolve_session_priority_with_source(flag, &config.provenance)
}

/// The warning a launch prints when it resolved a level from some layer but
/// creates no session record that could carry it
/// (`specs/Inbox-Prioritization.md`, Session Priority → Lifecycle).
///
/// `None` when nothing set a level: the default is what every unrecorded
/// session reads as anyway, so there is nothing being ignored to warn about.
/// `why` says what the launch is and what to do instead.
#[must_use]
pub fn unstored_priority_warning(resolved: &ResolvedPriority, why: &str) -> Option<String> {
    let source = resolved.source.as_deref()?;
    Some(format!(
        "warning: session priority {} (from {source}) is not stored: {why}",
        resolved.level
    ))
}

/// Print [`unstored_priority_warning`] to stderr, when there is one.
///
/// Stderr on purpose: the warning is for the person or agent that typed the
/// command, and stdout may be an agent's output a caller parses. Best effort:
/// stderr may be a terminal that is gone, and a failed write must not panic
/// (`specs/Logging-Guidelines.md` § Panics).
pub fn warn_if_priority_unstored(resolved: &ResolvedPriority, why: &str) {
    if let Some(warning) = unstored_priority_warning(resolved, why) {
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{warning}\n"));
    }
}

impl ResolvedPriority {
    /// Whether `--priority` itself chose the level, as opposed to an inherited
    /// `AH_PRIORITY`, a configured default or nothing.
    #[must_use]
    pub fn is_explicit(&self) -> bool {
        self.source.as_deref() == Some(FLAG_LABEL)
    }
}

// ---------------------------------------------------------------------------
// Where an unrecorded launch's level is stored
// ---------------------------------------------------------------------------

/// Set by a recorded launch on the `--no-record` child its recorder re-execs,
/// to the id of the session whose row the launch registered.
///
/// The child is an unrecorded launch in its own right; this is how it knows
/// that its launcher already wrote its session row. Scrubbed before the agent
/// starts (`crate::agent::start::INTERNAL_ENV_VARS`), so it describes exactly
/// one hop.
pub const LAUNCH_SESSION_REGISTERED_ENV: &str = "AH_LAUNCH_SESSION_REGISTERED";

/// The session whose row the recording launcher that re-exec'd this process
/// registered for it ([`LAUNCH_SESSION_REGISTERED_ENV`]), while this process
/// still has the variable (it is scrubbed before the agent starts).
#[must_use]
pub fn launch_registered_session_id() -> Option<String> {
    non_empty_env(LAUNCH_SESSION_REGISTERED_ENV)
}

/// The task-manager socket a recorder exports to the command it records, next
/// to [`SESSION_ID_ENV`] (`ah_tui::record`, whenever the recorder reports to a
/// task manager).
const TASK_MANAGER_SOCKET_ENV: &str = "AH_TASK_MANAGER_SOCKET";

/// The session id a recorder that reports to a task manager exports to the
/// command it records.
const SESSION_ID_ENV: &str = "AH_SESSION_ID";

/// Who holds the session record an **unrecorded** launch — a `--no-record`
/// launcher, or the `ah agent start` command — runs inside.
///
/// The one answer both of those launches act on
/// ([`settle_unrecorded_launch_priority`]), so they cannot disagree about
/// whether a level they resolved is stored somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRecordHolder {
    /// A Direct API launch: the remote server creates the session, with the
    /// level on its request.
    RemoteServer,
    /// The launcher that started this process registered the row, with the
    /// level: a detached child's launcher, or the recording launcher whose
    /// `--no-record` child this is ([`LAUNCH_SESSION_REGISTERED_ENV`]).
    Launcher,
    /// A recorder reporting the session to the task manager listening on
    /// `socket`: the recorder exports `AH_TASK_MANAGER_SOCKET` (and the
    /// session's `AH_SESSION_ID`) only when it reports to one, and the session
    /// it reports is what every session view lists. That owner — a local task
    /// manager, the daemon's executor, or the daemon behind a bare
    /// `ah agent record` — keeps or creates the record.
    TaskManager {
        /// The socket the enclosing recorder reports to.
        socket: PathBuf,
        /// The session the recorder reports, when it named one.
        session_id: Option<String>,
    },
}

/// Who holds the session record of an unrecorded launch in this process, or
/// `None` when nothing does.
///
/// `task_manager_socket` is the socket the launch was given: `ah agent start`
/// passes its `--task-manager-socket` (whose clap default is
/// `AH_TASK_MANAGER_SOCKET`), a launcher `None` to read the variable.
///
/// `None` means the launch creates no session record a session list, the
/// inbox or `ah session priority` can see: no recorder reports it to a task
/// manager, no launcher registered a row, and no remote server holds it
/// (`specs/Inbox-Prioritization.md`, Session Priority → Lifecycle).
#[must_use]
pub fn session_record_holder(task_manager_socket: Option<&Path>) -> Option<SessionRecordHolder> {
    if crate::common_agent_flags::rest_base_url_is_configured() {
        return Some(SessionRecordHolder::RemoteServer);
    }
    if crate::detach::detached_child_session_id().is_some()
        || non_empty_env(LAUNCH_SESSION_REGISTERED_ENV).is_some()
    {
        return Some(SessionRecordHolder::Launcher);
    }
    let socket = match task_manager_socket {
        Some(socket) => Some(socket.to_path_buf()),
        None => non_empty_env(TASK_MANAGER_SOCKET_ENV).map(PathBuf::from),
    }
    .filter(|socket| !socket.as_os_str().is_empty())?;
    Some(SessionRecordHolder::TaskManager {
        socket,
        session_id: non_empty_env(SESSION_ID_ENV),
    })
}

/// Whether session `id` is the one this process's launcher registered a row
/// for: a detached child's (`crate::detach::detached_child_session_id`) or a
/// recorded launch's `--no-record` child's ([`LAUNCH_SESSION_REGISTERED_ENV`],
/// which the recorder sets to the session it registered). Read before the
/// launch scrubs its environment.
#[must_use]
pub fn registered_by_launcher(id: &str) -> bool {
    crate::detach::detached_child_session_id().as_deref() == Some(id)
        || non_empty_env(LAUNCH_SESSION_REGISTERED_ENV).as_deref() == Some(id)
}

/// Refuse a launch whose `--name` (`requested`) a live session holds, without
/// `--replace` (`specs/Session-Handles.md` SH-AREQ5), before the launch does
/// anything: the refusal names the holder
/// ([`ah_local_db::Error::SessionNameHeld`]).
///
/// `recorded` is whether this launch records itself (no `--no-record`), and
/// so whether its row will be one of its own, not yet written, rather than
/// the row of the session an enclosing recorder reports (`AH_SESSION_ID`).
/// Checked against the row the launch will register, which is never its own
/// competitor ([`crate::run_sessions::RunSessions::refuse_a_held_launch_name`]).
/// Nothing is checked for a launch whose launcher already registered its row
/// (a detached child, a recorded launch's `--no-record` child): that launcher
/// checked the name before it started this process.
pub async fn refuse_a_held_launch_name(
    requested: Option<&crate::run_sessions::RequestedName>,
    recorded: bool,
) -> anyhow::Result<()> {
    let Some(requested) = requested else {
        return Ok(());
    };
    if crate::detach::detached_child_session_id().is_some()
        || non_empty_env(LAUNCH_SESSION_REGISTERED_ENV).is_some()
    {
        return Ok(());
    }
    let session_id = if recorded {
        None
    } else {
        non_empty_env(SESSION_ID_ENV)
    }
    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    crate::run_sessions::RunSessions::refuse_a_held_launch_name(&session_id, requested).await
}

/// The session row an unrecorded launch registered itself, because the
/// recorder it runs under reports to the local daemon and nothing had written
/// the row yet; settled with [`AdoptedSessionRow::settle`] when the launch
/// returns.
pub struct AdoptedSessionRow {
    sessions: crate::run_sessions::RunSessions,
    session_id: String,
    /// The launch's stop signals, handled since before the row was written
    /// (`crate::agent::launch_wait::PendingStopSignals`): until the agent is
    /// spawned, one settles the row `stopped` and ends the launch.
    stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,
}

impl AdoptedSessionRow {
    /// The row of `session_id` that `sessions` registered, with no stop-signal
    /// handling: what a test that settles a real row through
    /// [`Self::settle`] needs. Its one caller, `agent::launch_wait`'s tests,
    /// is Unix-only.
    #[cfg(all(test, unix))]
    pub(crate) fn for_tests(sessions: crate::run_sessions::RunSessions, session_id: &str) -> Self {
        Self {
            sessions,
            session_id: session_id.to_string(),
            stop_signals: None,
        }
    }

    /// Where the row lives, which the launch hands to
    /// `AgentStartArgs::adopted_session_row` so that a launch ending in
    /// `process::exit` settles it first ([`settle_adopted_session_row`]).
    #[must_use]
    pub fn location(&self) -> AdoptedRowLocation {
        AdoptedRowLocation {
            session_id: self.session_id.clone(),
            database_path: self.sessions.database_path().to_path_buf(),
            stop_signals: self.stop_signals.clone(),
            daemon: None,
        }
    }

    /// Write the row's terminal state from the launch's result (an operator's
    /// `stopped` is kept).
    pub async fn settle<T>(self, result: &anyhow::Result<T>) {
        // Taken over first, so a stop signal arriving now cannot settle the
        // row a second time; held (the process does not die by one) until
        // the row is written.
        let _held = match self.stop_signals.as_ref() {
            Some(stop_signals) => stop_signals.take().await,
            None => None,
        };
        crate::detach::settle_launch_session(
            Some(&self.sessions),
            &self.session_id,
            terminal_outcome(result.is_ok()),
        )
        .await;
    }
}

/// The session row an unrecorded launch registered ([`AdoptedSessionRow`]):
/// its session and the database file it was written to.
///
/// The file is carried rather than resolved again because the launch scrubs
/// `AH_HOME` and `AH_DAEMON_DB_PATH` from its own environment before it starts
/// the agent; resolving it afterwards opens another database, and the settle
/// updates nothing.
#[derive(Debug, Clone)]
pub struct AdoptedRowLocation {
    /// The session the row is for.
    pub session_id: String,
    /// The daemon database the row was registered in.
    pub database_path: PathBuf,
    /// The launch's stop-signal handling, for the launch to take over when it
    /// spawns its agent ([`AdoptedRowLocation::stop_signals`]). Read on Unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,
    /// The daemon the row must be settled through, for a row only the daemon
    /// writes (a connector launch's registered session); `None` settles it
    /// through whichever daemon runs, or in the file.
    daemon: Option<crate::session_write::SessionWriteRoute>,
}

impl AdoptedRowLocation {
    /// The row a recorded foreground launch registered, for the stop-signal
    /// handling it installed before the registration to settle
    /// (`crate::agent::launch_wait::PendingStopSignals::watch`) until its
    /// recorder handles stop signals itself (G5).
    pub(crate) fn of_registered_row(
        sessions: &crate::run_sessions::RunSessions,
        session_id: &str,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            database_path: sessions.database_path().to_path_buf(),
            stop_signals: None,
            daemon: None,
        }
    }

    /// The row of `session_id` in the daemon database at `database_path`, with
    /// no stop-signal handling: what a test that settles a real row needs.
    #[cfg(all(test, unix))]
    pub(crate) fn for_tests(session_id: &str, database_path: &Path) -> Self {
        Self {
            session_id: session_id.to_string(),
            database_path: database_path.to_path_buf(),
            stop_signals: None,
            daemon: None,
        }
    }

    /// The row of `session_id` that the daemon `daemon` names registered for
    /// this launch's connectors
    /// (`crate::agent::connector_session::RegisteredConnectorSession`), with
    /// no stop-signal handling installed before it: the launch waits for its
    /// agent and settles the row with the agent's end through that daemon
    /// only, as `specs/Department-SaaS-Connectors.md` § "How the launch asks,
    /// and how long the session lives" says; with no daemon answering then,
    /// the row is left to its startup sweep.
    pub(crate) fn registered(
        session_id: &str,
        daemon: crate::session_write::SessionWriteRoute,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            database_path: daemon.database().to_path_buf(),
            stop_signals: None,
            daemon: Some(daemon),
        }
    }

    /// This location with `stop_signals` as its stop-signal handling, which
    /// the launch takes over when it spawns its agent.
    #[must_use]
    pub(crate) fn with_stop_signals(
        mut self,
        stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,
    ) -> Self {
        self.stop_signals = stop_signals;
        self
    }

    /// The stop-signal handling installed before the row was registered, if
    /// any, which the launch takes over before it spawns or re-runs itself
    /// (`crate::agent::launch_wait::AdoptedStopSignals::take`).
    #[cfg(unix)]
    pub(crate) fn stop_signals(&self) -> Option<&crate::agent::launch_wait::AdoptedStopSignals> {
        self.stop_signals.as_ref()
    }
}

/// What [`settle_unrecorded_launch_priority`] leaves an unrecorded launch to
/// carry into its run: the session row it registered, if it registered one,
/// and its stop-signal handling, installed **before** the registration was
/// attempted and so present whether or not that succeeded
/// (`crate::agent::launch_wait::PendingStopSignals`).
///
/// The handling is carried apart from the row because a launch that re-runs
/// itself — into a delegated scope (`--sandbox`) or inside a branch view —
/// must take it over before the re-run in either case: left acting, it ends
/// the launch on the first stop signal by that signal, before the re-run's
/// own handling has stopped the scope or torn down the view.
#[derive(Default)]
pub struct LaunchAdoption {
    row: Option<AdoptedSessionRow>,
    stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,
}

impl LaunchAdoption {
    /// What a launch carries after a registration that produced `row`
    /// (`None`: it failed), with the handling `pending` installed before it
    /// (`None`: it could not be installed). With a row, the handling settles
    /// it `stopped` on a stop signal until the launch takes it over; without
    /// one, it just ends the launch by the signal, as it would have ended
    /// without the handling.
    pub(crate) fn after_registration(
        pending: Option<crate::agent::launch_wait::PendingStopSignals>,
        row: Option<(crate::run_sessions::RunSessions, String)>,
    ) -> Self {
        match row {
            Some((sessions, session_id)) => {
                let location = AdoptedRowLocation {
                    session_id: session_id.clone(),
                    database_path: sessions.database_path().to_path_buf(),
                    stop_signals: None,
                    daemon: None,
                };
                let stop_signals = pending.map(|pending| pending.watch(Some(location)));
                Self {
                    row: Some(AdoptedSessionRow {
                        sessions,
                        session_id,
                        stop_signals: stop_signals.clone(),
                    }),
                    stop_signals,
                }
            }
            None => Self {
                row: None,
                stop_signals: pending.map(|pending| pending.watch(None)),
            },
        }
    }

    /// The row this launch registered, if it did.
    #[must_use]
    pub fn row(&self) -> Option<&AdoptedSessionRow> {
        self.row.as_ref()
    }

    /// Hand the row's location and the stop-signal handling to the run that
    /// may end this process (`AgentStartArgs::adopted_session_row`,
    /// `AgentStartArgs::launch_stop_signals`), which settles the row and takes
    /// the handling over where it must.
    pub fn hand_to(&self, args: &mut crate::agent::start::AgentStartArgs) {
        args.adopted_session_row = self.row.as_ref().map(AdoptedSessionRow::location);
        args.launch_stop_signals = self.stop_signals.clone();
    }

    /// Settle the registered row from the launch's result, for a run that
    /// returned ([`AdoptedSessionRow::settle`]); nothing without a row.
    pub async fn settle<T>(self, result: &anyhow::Result<T>) {
        if let Some(row) = self.row {
            row.settle(result).await;
        }
    }
}

/// How the agent of a launch that registered its own row ended, as the launch
/// that waited for it saw it ([`settle_adopted_session_row`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptedRunEnd {
    /// The agent exited successfully: the row reads `completed`.
    ///
    /// No end of an agent reads `failed`: an unsuccessful exit nobody
    /// stopped is [`Self::Interrupted`] (`specs/Session-Activity-States.md`
    /// § How an execution ends, decision 2), and a failure the launch
    /// observes itself is settled from its result
    /// ([`AdoptedSessionRow::settle`]).
    Succeeded,
    /// The launch was told to stop (the sandbox's `SIGQUIT`, or a `SIGINT`
    /// its agent then exited on) and stopped its agent: the row reads
    /// `stopped`, the status `ah session stop` writes for the same fact.
    Stopped,
    /// The launch lost its terminal (`SIGHUP`) or received a `SIGTERM` (a
    /// reboot or a logout), and its agent ended with it, or the agent, which
    /// nobody stopped, died by a signal or exited with a non-zero code (a
    /// crash): nobody decided the run stops, so the row reads `interrupted`,
    /// a lost execution that stays resumable
    /// (`specs/Session-Activity-States.md` § A stop or a lost execution does
    /// not end a session, NI-OD5, and § How an execution ends, decisions 1
    /// and 2).
    Interrupted,
}

impl AdoptedRunEnd {
    /// How a run the launch ended on stop signal `signal` reads: a hangup or
    /// a `SIGTERM` is a lost execution (`interrupted`), any other stop signal
    /// (`SIGINT`, the sandbox's `SIGQUIT`) a deliberate stop (`stopped`).
    ///
    /// A launch cannot tell a reboot's or a logout's `SIGTERM` from any
    /// other. A daemon that stops the launch with one (`ah session stop` of a
    /// detached launch) writes `stopping` to the row before it signals, and
    /// the settlement keeps that stop over this `interrupted`
    /// (`crate::detach::settle_interrupted_launch_session`).
    ///
    /// `signal` is a C `int` (`std::ffi::c_int`, what `libc::c_int` names on
    /// Unix): `libc` is a dependency on Unix only.
    pub fn of_stop_signal(signal: std::ffi::c_int) -> Self {
        // Windows has neither signal: every stop there is deliberate.
        #[cfg(unix)]
        const LOST: [std::ffi::c_int; 2] = [libc::SIGHUP, libc::SIGTERM];
        #[cfg(not(unix))]
        const LOST: [std::ffi::c_int; 0] = [];
        if LOST.contains(&signal) {
            Self::Interrupted
        } else {
            Self::Stopped
        }
    }
}

/// Settle the row an unrecorded launch registered from a process about to
/// exit with its agent's status: `ah agent start` waits for the agent and then
/// `process::exit`s with its code, so the caller holding the
/// [`AdoptedSessionRow`] never runs.
///
/// A launch killed outright (`SIGKILL`) settles nothing; its row stays
/// `running` until the daemon's startup sweep
/// (`crate::daemon::runtime`'s `mark_running_sessions_interrupted`) reads it as
/// `interrupted`, which remains the backstop for that case.
pub async fn settle_adopted_session_row(location: &AdoptedRowLocation, end: AdoptedRunEnd) {
    let sessions = match &location.daemon {
        // A row only the daemon writes: through that daemon, or not at all.
        Some(daemon) => Some(crate::run_sessions::RunSessions::through_daemon_only(
            daemon.clone(),
            &location.session_id,
        )),
        None => {
            crate::run_sessions::RunSessions::with_database_path(
                &location.database_path,
                &location.session_id,
            )
            .await
        }
    };
    match end {
        AdoptedRunEnd::Succeeded => {
            crate::detach::settle_launch_session(
                sessions.as_ref(),
                &location.session_id,
                terminal_outcome(true),
            )
            .await;
        }
        AdoptedRunEnd::Stopped => {
            crate::detach::settle_stopped_launch_session(sessions.as_ref(), &location.session_id)
                .await;
        }
        AdoptedRunEnd::Interrupted => {
            crate::detach::settle_interrupted_launch_session(
                sessions.as_ref(),
                &location.session_id,
            )
            .await;
        }
    }
}

/// Reach the local daemon the enclosing recorder reports to — the one it
/// discovers or is starting — before this launch writes a row there.
///
/// The row must be written while that daemon runs (its startup sweep stops
/// every `running` row it finds; see `crate::detach::register_launch_session`),
/// but this launch must neither start a second daemon beside the recorder's
/// nor replace the one the recorder is starting. So it runs the recorder's own
/// discovery (`ah_tui::record::recording_daemon_ensure_options`): the same PID
/// file, control socket and daemon command, under the same per-PID-file spawn
/// lock, accepting whatever daemon payload runs. A recorder that is starting
/// the daemon holds that lock, so this waits for its start and joins the
/// daemon it started; if this launch gets the lock first, it starts exactly the
/// daemon the recorder would have, which the recorder then joins.
///
/// (It used to call `crate::rest_cli::ensure_local_daemon_started`, whose
/// strict payload-version match read the recorder's freshly started daemon —
/// which records the plain package version — as a stale build and terminated
/// it moments after it signalled readiness.)
async fn join_recording_daemon() {
    let started = std::time::Instant::now();
    match crate::run_sessions::within_launch_daemon_wait(
        "joining the daemon this launch's recorder reports to",
        crate::daemon::launchd_start::ensure_daemon_running(
            ah_tui::record::recording_daemon_ensure_options(),
        ),
    )
    .await
    {
        None => {}
        Some(Ok(stream)) => drop(stream),
        Some(Err(error)) => tracing::warn!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "could not reach the daemon this launch's recorder reports to before registering \
             the session row: {error:#}"
        ),
    }
}

fn terminal_outcome(succeeded: bool) -> ah_notification_routing::TerminalOutcome {
    if succeeded {
        ah_notification_routing::TerminalOutcome::Succeeded
    } else {
        ah_notification_routing::TerminalOutcome::Failed
    }
}

/// Make sure the level an **unrecorded** launch resolved lands on the session
/// record it runs inside — or say that it cannot.
///
/// * No holder ([`session_record_holder`] is `None`): warn that the level is
///   not stored, with `unstored_why`.
/// * A remote server or the launcher holds the record: it was created with the
///   level; nothing to do.
/// * A recorder reports the session to the **local daemon** and the daemon
///   database has no row for it yet — a bare
///   `ah agent record --session-id … --task-manager-socket … -- ah … --no-record`,
///   which used to leave a row-less session the list showed at `normal`: the
///   launch registers the row with its level (`launch` describes it) and
///   returns it, to be settled when the launch returns, together with the
///   stop-signal handling it installed for it ([`LaunchAdoption`], which
///   carries the handling even when the registration failed).
/// * Any other task manager, or a row that exists: its owner set the level when
///   it created the session. Only an explicit `--priority` that differs from
///   the stored level (or that cannot be compared, for a task manager other
///   than the local daemon) is reported as not applied; an inherited
///   `AH_PRIORITY` or configured default is the ambient setting the owner
///   resolved too.
///
/// Fails only when that registration refuses the launch's `--name`, held by a
/// live session without `--replace` (`specs/Session-Handles.md` SH-AREQ5); the
/// launch must then not start.
pub async fn settle_unrecorded_launch_priority(
    resolved: &ResolvedPriority,
    task_manager_socket: Option<&Path>,
    launch: impl FnOnce() -> crate::detach::LaunchSession,
    unstored_why: &str,
) -> anyhow::Result<LaunchAdoption> {
    let (socket, session_id) = match session_record_holder(task_manager_socket) {
        None => {
            warn_if_priority_unstored(resolved, unstored_why);
            return Ok(LaunchAdoption::default());
        }
        Some(SessionRecordHolder::RemoteServer | SessionRecordHolder::Launcher) => {
            return Ok(LaunchAdoption::default());
        }
        Some(SessionRecordHolder::TaskManager { socket, session_id }) => (socket, session_id),
    };
    let mut launch = launch();
    // Every way out below but the registration leaves the row to its owner,
    // and the row's name with it: a `--name` this launch asked for is then
    // not the session's, and is said to be dropped rather than dropped in
    // silence.
    let requested_name = launch.name.clone();
    let name_unrecorded = |why: &str| {
        crate::detach::warn_if_name_unrecorded(requested_name.as_ref(), why);
    };
    let stored = match session_id.filter(|_| is_local_daemon_socket(&socket)) {
        Some(session_id) => {
            let sessions = crate::run_sessions::RunSessions::open(&session_id).await;
            match sessions.as_ref() {
                Some(opened) => match daemon_row(opened).await {
                    DaemonRow::Stored(level) => {
                        name_unrecorded(
                            "the session this launch runs in already has a row, written by the \
                             recorder's owner, and keeps the name that owner gave it",
                        );
                        Some(level)
                    }
                    // Not written over: the registration below is a full
                    // upsert, so a row that exists but could not be read would
                    // lose its owner's columns (and level) to this launch's.
                    DaemonRow::Unreadable => {
                        name_unrecorded(
                            "the row of the session this launch runs in could not be read, so \
                             it is left as it is",
                        );
                        None
                    }
                    DaemonRow::Absent => {
                        launch.priority = resolved.level;
                        // From before the row exists, a stop signal must not
                        // end this launch by its default action and leave the
                        // row `running`: once the row is written it settles
                        // it `stopped` until the agent is spawned.
                        let pending = crate::agent::launch_wait::PendingStopSignals::install()
                            .map_err(|error| {
                                tracing::warn!(
                                    "could not handle stop signals before registering the \
                                     session row; one that arrives before the agent is \
                                     spawned leaves the row to the daemon's startup sweep: \
                                     {error}"
                                );
                            })
                            .ok();
                        // The recorder's daemon, joined — never started
                        // beside it or replaced — before the row is written,
                        // for the startup sweep's sake; see
                        // `join_recording_daemon`.
                        join_recording_daemon().await;
                        let registered = crate::detach::register_launch_session(
                            &launch,
                            &session_id,
                            crate::detach::FOREGROUND_LAUNCH_ROLE,
                            false,
                        )
                        // A `--name` a live session holds refuses the launch
                        // here, before its agent starts (SH-AREQ5).
                        .await?
                        .registered();
                        return Ok(LaunchAdoption::after_registration(
                            pending,
                            registered.map(|sessions| (sessions, session_id)),
                        ));
                    }
                },
                None => {
                    name_unrecorded("the session database could not be opened");
                    None
                }
            }
        }
        None => {
            name_unrecorded(
                "this launch reports to a task manager other than this machine's daemon, which \
                 owns its session record",
            );
            None
        }
    };
    if resolved.is_explicit() && stored != Some(resolved.level) {
        warn_if_priority_unstored(
            resolved,
            "this launch reports to a task manager that owns its session record and set its \
             level when it created it; change it with `ah session priority`",
        );
    }
    Ok(LaunchAdoption::default())
}

/// What the daemon database holds for the session an unrecorded launch runs
/// inside, as far as registering it is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonRow {
    /// A row exists, at this level; its owner created it.
    Stored(SessionPriority),
    /// No row exists: the launch registers one with its level.
    Absent,
    /// The lookup failed, so whether a row exists is unknown: nothing is
    /// written (the registration would overwrite one that does).
    Unreadable,
}

/// Classify the daemon database's row for `sessions`' session.
async fn daemon_row(sessions: &crate::run_sessions::RunSessions) -> DaemonRow {
    match sessions.run_priority().await {
        Ok(Some(level)) => DaemonRow::Stored(level),
        Ok(None) => DaemonRow::Absent,
        Err(error) => {
            tracing::warn!(
                session_id = sessions.run_id(),
                "could not read the session's row in the daemon database, so this launch \
                 leaves it as it is rather than registering it with its own level: {error:#}"
            );
            DaemonRow::Unreadable
        }
    }
}

/// Whether `socket` is the local daemon's task-manager socket, whose sessions
/// live in the daemon database this process opens: either socket of an
/// `AH_HOME` daemon (`specs/Auto-Daemonization.md` AD-AREQ10).
fn is_local_daemon_socket(socket: &Path) -> bool {
    ah_core::task_manager_wire::task_manager_socket_candidates()
        .iter()
        .any(|daemon| {
            socket == daemon
                || matches!(
                    (std::fs::canonicalize(socket), std::fs::canonicalize(daemon)),
                    (Ok(a), Ok(b)) if a == b
                )
        })
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// How `--priority` is named when it is the layer that chose the level.
const FLAG_LABEL: &str = "--priority";

/// `--priority`'s environment and file spellings (`crate::layered_setting`).
const PRIORITY_SETTING: LayeredSetting = LayeredSetting {
    env_var: PRIORITY_ENV_VAR,
    env_key: ENV_PRIORITY_KEY,
    env_label: "session priority",
    file_key: DEFAULT_PRIORITY_KEY,
    file_label: "[inbox] default-priority",
    expected: "one of urgent, high, normal, low",
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Writes one layer file, or none for `None`, and returns its path.
    fn layer(dir: &Path, name: &str, level: Option<&str>) -> Option<std::path::PathBuf> {
        let path = dir.join(format!("{name}.toml"));
        let body = match level {
            Some(level) => format!("[inbox]\ndefault-priority = \"{level}\"\n"),
            // A layer that exists but says nothing about priority, so the
            // test also proves an unrelated file does not reset the value.
            None => "ui = \"tui\"\n".to_string(),
        };
        std::fs::write(&path, body).expect("write layer");
        Some(path)
    }

    /// The four file scopes, lowest first: system, user, repo, repo-user.
    fn resolve(
        dir: &Path,
        files: [Option<&str>; 4],
        env: Option<&str>,
        flag: Option<SessionPriority>,
    ) -> Result<SessionPriority> {
        let [system, user, repo, repo_user] = files;
        let paths = config_core::paths::Paths {
            system: layer(dir, "system", system).expect("system path"),
            user: layer(dir, "user", user).expect("user path"),
            repo: layer(dir, "repo", repo),
            repo_user: layer(dir, "repo-user", repo_user),
            cli_config: None,
        };
        // The environment layer is read from the process environment by the
        // real loader, which is what makes this test `#[serial]`.
        match env {
            Some(value) => unsafe { std::env::set_var(PRIORITY_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(PRIORITY_ENV_VAR) },
        }
        let loaded = config_core::load_all(&paths, None);
        unsafe { std::env::remove_var(PRIORITY_ENV_VAR) };
        let resolved = loaded.expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load (an invalid level must reach the resolver, not drop \
             its file): {:?}",
            resolved.layer_errors
        );
        resolve_session_priority(flag, &resolved.provenance)
    }

    /// `--priority` beats `AH_PRIORITY`, which beats repo-user, repo, user and
    /// system `[inbox] default-priority`; nothing set resolves to normal; an
    /// invalid value in any layer is an error naming the layer.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#surfaces
    #[test]
    #[serial_test::serial(env)]
    fn test_priority_resolution_precedence() {
        use SessionPriority::*;
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let all = Some;

        // Nothing set anywhere: the default, applied after the merge.
        assert_eq!(resolve(dir, [None; 4], None, None).unwrap(), Normal);

        // Each file scope alone is honored...
        assert_eq!(
            resolve(dir, [Some("low"), None, None, None], None, None).unwrap(),
            Low
        );
        assert_eq!(
            resolve(dir, [None, Some("high"), None, None], None, None).unwrap(),
            High
        );
        assert_eq!(
            resolve(dir, [None, None, Some("urgent"), None], None, None).unwrap(),
            Urgent
        );
        assert_eq!(
            resolve(dir, [None, None, None, Some("low")], None, None).unwrap(),
            Low
        );
        // ...and each beats every scope below it.
        let stacked = [Some("low"), Some("high"), Some("urgent"), Some("normal")];
        assert_eq!(
            resolve(dir, stacked, None, None).unwrap(),
            Normal,
            "repo-user wins"
        );
        assert_eq!(
            resolve(
                dir,
                [Some("low"), Some("high"), Some("urgent"), None],
                None,
                None
            )
            .unwrap(),
            Urgent,
            "repo beats user and system"
        );
        assert_eq!(
            resolve(dir, [Some("low"), Some("high"), None, None], None, None).unwrap(),
            High,
            "user beats system"
        );

        // AH_PRIORITY beats every file layer; --priority beats AH_PRIORITY.
        assert_eq!(resolve(dir, stacked, Some("low"), None).unwrap(), Low);
        assert_eq!(resolve(dir, stacked, Some("low"), all(High)).unwrap(), High);
        assert_eq!(resolve(dir, [None; 4], None, all(Urgent)).unwrap(), Urgent);

        // An invalid value in any layer is an error that names the layer, by
        // its exact phrase: the whole message up to the parser's own reason is
        // compared, so labelling the user layer "the repo-user configuration
        // layer" (or any layer as another) fails here rather than passing on
        // a shared substring.
        // (file layers, AH_PRIORITY, the exact message prefix)
        type Case<'a> = ([Option<&'a str>; 4], Option<&'a str>, &'a str);
        let cases: [Case; 5] = [
            (
                [Some("critical"), None, None, None],
                None,
                "invalid [inbox] default-priority in the system configuration layer: ",
            ),
            (
                [None, Some("critical"), None, None],
                None,
                "invalid [inbox] default-priority in the user configuration layer: ",
            ),
            (
                [None, None, Some("critical"), None],
                None,
                "invalid [inbox] default-priority in the repo configuration layer: ",
            ),
            (
                [None, None, None, Some("critical")],
                None,
                "invalid [inbox] default-priority in the repo-user configuration layer: ",
            ),
            (
                [None; 4],
                Some("critical"),
                "invalid session priority in the AH_PRIORITY environment variable: ",
            ),
        ];
        for (files, env, prefix) in cases {
            let error = resolve(dir, files, env, None).expect_err("an invalid level is refused");
            let message = format!("{error:#}");
            assert!(
                message.starts_with(prefix) && message.contains("'critical'"),
                "the error is exactly `{prefix}<reason naming 'critical'>`: {message}"
            );
        }
        // Including a layer the flag would have overridden.
        let error = resolve(dir, [None, None, Some("critical"), None], None, all(High))
            .expect_err("a broken lower layer is reported even under the flag");
        assert!(
            format!("{error:#}")
                .starts_with("invalid [inbox] default-priority in the repo configuration layer: "),
            "{error:#}"
        );
    }

    /// The `--config` file sits above `AH_PRIORITY`, as for every other key,
    /// and a file that writes the environment's bare top-level `priority` is
    /// not taken for the environment (both were once ranked by key, not by
    /// layer).
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md
    #[test]
    #[serial_test::serial(env)]
    fn test_priority_ranks_layers_by_scope() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let write = |name: &str, body: &str| {
            let path = dir.join(format!("{name}.toml"));
            std::fs::write(&path, body).expect("write layer");
            path
        };
        let load = |system: &str, user: &str, cli: Option<&str>, env: Option<&str>| {
            let paths = config_core::paths::Paths {
                system: write("system", system),
                user: write("user", user),
                repo: None,
                repo_user: None,
                cli_config: cli.map(|body| write("cli", body)),
            };
            match env {
                Some(value) => unsafe { std::env::set_var(PRIORITY_ENV_VAR, value) },
                None => unsafe { std::env::remove_var(PRIORITY_ENV_VAR) },
            }
            let resolved = config_core::load_all(&paths, None).expect("load layers");
            resolve_session_priority(None, &resolved.provenance).expect("resolve")
        };
        let quiet = "ui = \"tui\"\n";

        assert_eq!(
            load(
                quiet,
                quiet,
                Some("[inbox]\ndefault-priority = \"urgent\"\n"),
                Some("low")
            ),
            SessionPriority::Urgent,
            "the --config file beats AH_PRIORITY"
        );
        assert_eq!(
            load(
                "priority = \"urgent\"\n",
                "[inbox]\ndefault-priority = \"low\"\n",
                None,
                None
            ),
            SessionPriority::Low,
            "a top-level key in a file does not pose as the environment"
        );
    }

    /// The resolver names the layer that chose the level, by the same exact
    /// phrase its errors use, and the warning a launch prints when it cannot
    /// store the level quotes it; a level nobody set produces no warning.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#lifecycle
    #[test]
    #[serial_test::serial(env)]
    fn test_priority_resolution_names_its_source() {
        let _env = crate::test_env::EnvSnapshot::take();
        use SessionPriority::*;
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let source = |files, env, flag| {
            let [system, user, repo, repo_user]: [Option<&str>; 4] = files;
            let paths = config_core::paths::Paths {
                system: layer(dir, "system", system).expect("system path"),
                user: layer(dir, "user", user).expect("user path"),
                repo: layer(dir, "repo", repo),
                repo_user: layer(dir, "repo-user", repo_user),
                cli_config: None,
            };
            match env {
                Some(value) => unsafe { std::env::set_var(PRIORITY_ENV_VAR, value) },
                None => unsafe { std::env::remove_var(PRIORITY_ENV_VAR) },
            }
            let loaded = config_core::load_all(&paths, None);
            unsafe { std::env::remove_var(PRIORITY_ENV_VAR) };
            resolve_session_priority_with_source(flag, &loaded.expect("load").provenance)
                .expect("valid layers resolve")
        };

        type Case<'a> = (
            [Option<&'a str>; 4],
            Option<&'a str>,
            Option<SessionPriority>,
            SessionPriority,
            &'a str,
        );
        let cases: [Case; 6] = [
            (
                [Some("low"), None, None, None],
                None,
                None,
                Low,
                "the system configuration layer",
            ),
            (
                [Some("low"), Some("high"), None, None],
                None,
                None,
                High,
                "the user configuration layer",
            ),
            (
                [None, Some("high"), Some("urgent"), None],
                None,
                None,
                Urgent,
                "the repo configuration layer",
            ),
            (
                [None, None, Some("urgent"), Some("low")],
                None,
                None,
                Low,
                "the repo-user configuration layer",
            ),
            (
                [None, None, None, Some("low")],
                Some("high"),
                None,
                High,
                "the AH_PRIORITY environment variable",
            ),
            (
                [None, None, None, Some("low")],
                Some("high"),
                Some(Urgent),
                Urgent,
                "--priority",
            ),
        ];
        for (files, env, flag, level, expected) in cases {
            let resolved = source(files, env, flag);
            assert_eq!(resolved.level, level);
            assert_eq!(resolved.source.as_deref(), Some(expected));
            let warning = unstored_priority_warning(&resolved, "the launch is not recorded")
                .expect("a level some layer set is worth a warning when it is dropped");
            assert_eq!(
                warning,
                format!(
                    "warning: session priority {level} (from {expected}) is not stored: the \
                     launch is not recorded"
                )
            );
        }

        // Control: nothing set is the default, from nowhere, and dropping it
        // drops nothing.
        let unset = source([None; 4], None, None);
        assert_eq!(
            unset,
            ResolvedPriority {
                level: Normal,
                source: None
            }
        );
        assert_eq!(unstored_priority_warning(&unset, "whatever"), None);
    }

    /// A launch under the local daemon's recorder registers the session row
    /// only when the daemon database has none: a row it cannot read is not
    /// taken for an absent one, because the registration is a full upsert and
    /// would overwrite the row's owner (`settle_unrecorded_launch_priority`).
    ///
    /// Real SQLite: absent reads as absent, a registered row as its level, and
    /// a row whose `priority` cannot be decoded as unreadable.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#lifecycle
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_an_unreadable_daemon_row_is_not_registered_over() {
        let directory = tempfile::tempdir().expect("tempdir");
        let session_id = "6f1e5b0e-0000-4000-8000-0000000000a4";
        let runs = crate::run_sessions::RunSessions::with_database_path(
            &directory.path().join("daemon.sqlite"),
            session_id,
        )
        .await
        .expect("open the daemon database");

        assert_eq!(daemon_row(&runs).await, DaemonRow::Absent);

        runs.register_launch(&crate::run_sessions::LaunchRunDescriptor {
            unit: "claude",
            role: "daemon-executor",
            worker_noun: "workers",
            prompt: "owned by another writer".to_string(),
            workspace_path: directory.path(),
            workspace_provider: None,
            continuous_snapshots: None,
            agent: None,
            workers: &[],
            priority: SessionPriority::Low,
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: None,
            manager: None,
        })
        .await;
        assert_eq!(
            daemon_row(&runs).await,
            DaemonRow::Stored(SessionPriority::Low)
        );

        // A value the column's CHECK constraint keeps out, written past it on
        // one connection, so the row exists but cannot be decoded.
        let pool = runs.database_for_tests().database().pool();
        let mut connection = pool.acquire().await.expect("a connection");
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *connection)
            .await
            .expect("lift the CHECK constraint on this connection");
        sqlx::query("UPDATE sessions SET priority = 'bogus' WHERE id = ?")
            .bind(session_id)
            .execute(&mut *connection)
            .await
            .expect("write an undecodable level");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *connection)
            .await
            .expect("restore the CHECK constraint");
        drop(connection);

        assert!(
            runs.run_priority().await.is_err(),
            "a row that cannot be decoded is a read error, not an absent row"
        );
        assert_eq!(
            daemon_row(&runs).await,
            DaemonRow::Unreadable,
            "an unreadable row must not be classified as absent (which registers over it)"
        );
    }

    /// NI-M7 (1): a launch that received a `SIGTERM` (a reboot, a logout)
    /// or a `SIGHUP` lost its execution, `interrupted`; a `SIGINT` (a
    /// person's Ctrl-C) and the sandbox's `SIGQUIT` are deliberate stops,
    /// `stopped`. Every settlement of a launch's row reads its stop signal
    /// through this one rule.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_ni_m7_1_a_launchs_sigterm_is_interrupted_and_its_sigint_or_sigquit_stopped() {
        for (signal, end) in [
            (libc::SIGTERM, AdoptedRunEnd::Interrupted),
            (libc::SIGHUP, AdoptedRunEnd::Interrupted),
            (libc::SIGINT, AdoptedRunEnd::Stopped),
            (libc::SIGQUIT, AdoptedRunEnd::Stopped),
        ] {
            assert_eq!(
                AdoptedRunEnd::of_stop_signal(signal),
                end,
                "signal {signal}"
            );
        }
    }
}
