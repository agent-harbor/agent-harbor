// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet sessions in the local WebUI (Self-Hosted-Fleet M15,
//! `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! The workstation's daemon follows the sessions of its connected servers in
//! its lifecycle index (Federated-Remote-Daemon M2) and serves them to the
//! REST API through the installed [`FleetUpstream`]. This module is where the
//! session endpoints the local WebUI reads use it:
//!
//! - `GET /api/v1/sessions` merges the fleet's sessions into the local list
//!   ([`append_fleet_sessions`]). A fleet session is listed as a [`Session`]
//!   whose task labels carry its origin — `agentHarbor.server` (the catalog
//!   name) and `agentHarbor.executorId` (the enrolled executor) — the same
//!   labels a launch on the fleet is addressed with (M14), so the session
//!   object needs no new field.
//! - `GET /api/v1/sessions/{id}` of a fleet session answers the server's own
//!   view of it, with the origin labels added ([`fleet_session_view`]).
//! - `PATCH /api/v1/sessions/{id}` of a fleet session (a priority change)
//!   is the server's own, with the origin labels added to its answer
//!   (`handlers::sessions::update_session`).
//! - `GET /api/v1/sessions/{id}/events` of a fleet session follows the index
//!   ([`fleet_session_events`]): a `status` event now and on every change.
//!   That is what keeps the session cards live; it raises nothing.
//! - `GET /api/v1/sessions/{id}/pty` of a fleet session relays the server's
//!   PTY stream through an elevation of the session ([`fleet_session_pty`]):
//!   how the terminal panel plays an ended fleet session back, read-only.
//! - `GET /api/v1/sessions/{id}/terminal` of a fleet session is bridged to the
//!   session's terminal on its server ([`fleet_terminal_response`]), opened by
//!   the daemon's terminal opener (the transport `ah session attach` uses
//!   through the daemon, M13) with the catalog entry's credential, and the
//!   session is raised to its full event and PTY stream while the panel is
//!   open. Read-only (`mode=observer`) is passed on to the server and
//!   enforced here as well.
//!
//! Only a single-user server lists another server's sessions, and only one
//! with a [`FleetUpstream`] installed — the resident daemon. A hub or a
//! hosted deployment never has one, so nothing here changes them. A session
//! this server holds itself is always answered locally first.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    FilterQuery, RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionStatus,
    TASK_EXECUTOR_LABEL, TASK_SERVER_LABEL, TaskInfo, VcsInfo, WorkspaceInfo,
};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::fleet_upstream::{
    FleetPtyFrame, FleetSession, FleetSessionChange, FleetTerminal, FleetTerminalOptions,
    FleetUpstream, FleetUpstreamError,
};
use crate::handlers::sessions::{
    AUTO_READ_ONLY_REASON, SessionSseStream, TerminalWsQuery, UpstreamStep, downstream_message,
    frame_grid, public_session_event_json, take_leading_frame, terminal_hello, upstream_step,
    viewer_report,
};
use crate::state::AppState;

/// The fleet the session endpoints merge in: the installed upstream, on a
/// single-user server only.
pub(crate) fn upstream(state: &AppState) -> Option<Arc<dyn FleetUpstream>> {
    if !matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return None;
    }
    state.config.fleet_upstream.get()
}

/// This machine's name ([`ah_device_id::reported_device_name`]), when this
/// server is the workstation's daemon (it has a fleet): the host its own
/// sessions run on, which a session it launched does not record itself.
/// `None` on a hub, which runs no session of its own, or when the name is
/// unset or one a server would refuse.
pub(crate) fn local_host(state: &AppState) -> Option<String> {
    upstream(state)?;
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        ah_device_id::reported_device_name()
            .filter(|name| ah_rest_api_contract::valid_host_name(name))
    })
    .clone()
}

/// Name this machine as the host of each of `sessions` that names none,
/// on the workstation's daemon ([`local_host`]). A session another machine
/// registered (it withholds its workspace) is left as registered.
pub(crate) fn stamp_local_host<'a>(
    state: &AppState,
    sessions: impl IntoIterator<Item = &'a mut Session>,
) {
    let Some(host) = local_host(state) else {
        return;
    };
    for session in sessions {
        if session.workspace.host.is_none() && session.withheld.is_empty() {
            session.workspace.host = Some(host.clone());
        }
    }
}

/// The fleet's sessions, one per session id: two catalog names for the same
/// server list the same session twice, and the one whose name sorts first is
/// kept (a session id names one session wherever it is listed).
pub fn fleet_sessions(upstream: &dyn FleetUpstream) -> Vec<FleetSession> {
    let mut rows = upstream.sessions();
    rows.sort_by(|a, b| (&a.server, &a.session_id).cmp(&(&b.server, &b.session_id)));
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.session_id.clone()));
    rows
}

/// The fleet session `session_id`, when the index lists it.
pub fn find_fleet_session(upstream: &dyn FleetUpstream, session_id: &str) -> Option<FleetSession> {
    fleet_sessions(upstream).into_iter().find(|row| row.session_id == session_id)
}

/// Set `entry`'s origin as `labels`: its server and, when known, its executor.
pub(crate) fn set_origin_labels(labels: &mut HashMap<String, String>, entry: &FleetSession) {
    labels.insert(TASK_SERVER_LABEL.to_string(), entry.server.clone());
    match &entry.executor {
        Some(executor) => {
            labels.insert(TASK_EXECUTOR_LABEL.to_string(), executor.clone());
        }
        None => {
            labels.remove(TASK_EXECUTOR_LABEL);
        }
    }
}

/// The agent the index names, as a session's agent choice; an agent this
/// build does not know (or none) is reported as the default agent.
fn agent_choice(agent: Option<&str>) -> AgentChoice {
    let software = agent
        .and_then(|name| name.parse::<AgentSoftware>().ok())
        .unwrap_or(AgentSoftware::Claude);
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        // The model default is keyed by the agent's lowercase CLI name
        // (`claude`, `codex`, ...), not by its serialized form (`Claude`):
        // the index names no model, and the server's own view
        // ([`fleet_session_view`]) replaces this one when it can be read.
        model: ah_domain_types::model_defaults::provider_model(software.cli_arg()),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

/// The session object a fleet session is listed as: what the lifecycle index
/// knows (status, agent, repository, times) and its origin labels. The index
/// carries no prompt; the server's own view ([`fleet_session_view`]) does.
pub fn session_from_fleet(entry: &FleetSession) -> Session {
    let now = chrono::Utc::now();
    let created_at = entry.created_at.or(entry.updated_at).unwrap_or(now);
    let id = &entry.session_id;
    let mut labels = HashMap::new();
    set_origin_labels(&mut labels, entry);
    Session {
        cost: None,
        id: id.clone(),
        org_id: None,
        project_id: None,
        // The prompt's first line, as its server's frames name it: what a
        // front-end shows the session as until it opens the server's own view.
        task: TaskInfo {
            prompt: entry.title.clone().unwrap_or_default(),
            attachments: HashMap::new(),
            labels,
        },
        agent: agent_choice(entry.agent.as_deref()),
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: String::new(),
            snapshot_preference: Vec::new(),
            mount_path: String::new(),
            // The machine it runs on when its server knows it, else the
            // server that lists it (the session's origin labels name the
            // server either way).
            host: entry.host.clone().or_else(|| Some(entry.server.clone())),
            devcontainer_details: None,
            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: entry.repo.clone(),
            branch: entry.branch.clone(),
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        allowed_tools: None,
        status: entry.status.clone(),
        created_at,
        updated_at: entry.updated_at.unwrap_or(created_at),
        started_at: Some(created_at),
        ended_at: entry.ended_at,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        priority: Default::default(),
        origin_front_end: entry.origin_front_end.clone(),
        // As its server's frames and list carry them (FES-AREQ9), with what
        // its machine withholds, so a reader tells "withheld" from "not
        // known"; the full prompt and working directory come with the
        // server's own view.
        description: entry.description.clone(),
        handle: entry.handle.clone(),
        withheld: entry.withheld.clone(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{id}"),
            events: format!("/api/v1/sessions/{id}/events"),
            logs: format!("/api/v1/sessions/{id}/logs"),
        },
    }
}

/// Whether a list request can include fleet sessions at all: they belong to
/// no local task or project.
fn list_includes_fleet(filters: &FilterQuery) -> bool {
    filters.task_id.is_none() && filters.project_id.is_none()
}

/// Whether `session` passes the list's status, agent and identity filters.
fn passes_list_filters(session: &Session, filters: &FilterQuery) -> bool {
    crate::session_list_filters::passes_identity_filters(session, filters)
        && filters
            .status
            .as_deref()
            .is_none_or(|status| status.eq_ignore_ascii_case(&session.status.to_string()))
        && filters.agent.as_deref().is_none_or(|agent| {
            agent.eq_ignore_ascii_case(&session.agent.agent.software.to_string())
        })
}

/// The fleet sessions a list request with `filters` shows, leaving out those
/// `is_local` claims (this server holds a session of that id itself).
pub fn fleet_sessions_for_list(
    fleet: Vec<FleetSession>,
    filters: &FilterQuery,
    is_local: impl Fn(&str) -> bool,
) -> Vec<Session> {
    if !list_includes_fleet(filters) {
        return Vec::new();
    }
    fleet
        .iter()
        .filter(|entry| !is_local(&entry.session_id))
        .map(session_from_fleet)
        .filter(|session| passes_list_filters(session, filters))
        .collect()
}

/// Add the fleet's sessions to a list being built in `sessions`, before it is
/// sorted and paged; returns how many were added (for the total). A session
/// this server holds itself (in `local_ids`, or already in `sessions`) is not
/// listed twice.
pub(crate) fn append_fleet_sessions(
    state: &AppState,
    filters: &FilterQuery,
    local_ids: &HashSet<String>,
    sessions: &mut Vec<Session>,
) -> usize {
    let Some(upstream) = upstream(state) else {
        return 0;
    };
    let listed: HashSet<String> = sessions.iter().map(|session| session.id.clone()).collect();
    let fleet = fleet_sessions_for_list(fleet_sessions(upstream.as_ref()), filters, |id| {
        local_ids.contains(id) || listed.contains(id)
    });
    let added = fleet.len();
    sessions.extend(fleet);
    added
}

/// The ids of the fleet sessions a list with `filters` could show, for the
/// caller to ask its store which of them it holds itself.
pub(crate) fn fleet_session_ids(state: &AppState, filters: &FilterQuery) -> Vec<String> {
    match upstream(state) {
        Some(upstream) if list_includes_fleet(filters) => fleet_sessions(upstream.as_ref())
            .into_iter()
            .map(|row| row.session_id)
            .collect(),
        _ => Vec::new(),
    }
}

/// How long [`unindexed_fleet_session`] waits for each server.
const UNINDEXED_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `GET /api/v1/sessions/{id}` of a session neither this server nor its
/// fleet index holds: each online connected server is asked in turn, by
/// name, and the first that answers it is taken to hold it. The index can
/// lag its servers (a session created since the last change it applied, a
/// resync still reading pages); a front-end that was handed a session's id
/// must still be able to open it (FES-AREQ9). The answer carries its server
/// as its origin label, and the host its server reports.
pub(crate) async fn unindexed_fleet_session(
    upstream: &dyn FleetUpstream,
    session_id: &str,
) -> Option<Session> {
    let mut servers = upstream.servers();
    servers.retain(|server| server.state == "online");
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    for server in servers {
        let asked = tokio::time::timeout(
            UNINDEXED_LOOKUP_TIMEOUT,
            upstream.session(&server.name, session_id),
        )
        .await;
        match asked {
            Ok(Ok(mut session)) if session.id == session_id => {
                session.task.labels.insert(TASK_SERVER_LABEL.to_string(), server.name.clone());
                session.task.labels.remove(TASK_EXECUTOR_LABEL);
                if session.workspace.host.is_none() {
                    session.workspace.host = Some(server.name);
                }
                return Some(session);
            }
            Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
        }
    }
    None
}

/// `GET /api/v1/sessions/{id}` of a fleet session: the server's own view of
/// it (prompt and all) with its origin labels; the index's view when the
/// server cannot be asked right now.
pub(crate) async fn fleet_session_view(
    upstream: &dyn FleetUpstream,
    entry: &FleetSession,
) -> Session {
    match upstream.session(&entry.server, &entry.session_id).await {
        Ok(mut session) => {
            set_origin_labels(&mut session.task.labels, entry);
            session
        }
        Err(error) => {
            tracing::debug!(
                server = %entry.server,
                session_id = %entry.session_id,
                error = ?error,
                "serving a fleet session from the lifecycle index"
            );
            session_from_fleet(entry)
        }
    }
}

/// One `status` event of the session events stream, as the local stream
/// sends it.
fn status_event(status: SessionStatus) -> Result<Event, Infallible> {
    let event = SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64);
    Ok(Event::default()
        .event("session")
        .data(public_session_event_json(&event).to_string()))
}

/// What the events stream of a followed fleet session does with an index
/// change: send a status, end, or nothing.
#[derive(Debug, PartialEq)]
enum Followed {
    Status(SessionStatus),
    Gone,
    Unchanged,
}

/// Apply `change` to the followed session `(server, session_id)`, last sent
/// as `last`; `lookup` re-reads the index after a bulk change.
fn follow_change(
    change: FleetSessionChange,
    server: &str,
    session_id: &str,
    last: &SessionStatus,
    lookup: impl Fn() -> Option<FleetSession>,
) -> Followed {
    let current = match change {
        FleetSessionChange::Upserted(entry) => {
            if entry.server != server || entry.session_id != session_id {
                return Followed::Unchanged;
            }
            *entry
        }
        FleetSessionChange::Removed {
            server: removed_server,
            session_id: removed,
        } => {
            if removed_server == server && removed == session_id {
                return Followed::Gone;
            }
            return Followed::Unchanged;
        }
        FleetSessionChange::Rebuilt => match lookup() {
            Some(entry) => entry,
            None => return Followed::Gone,
        },
    };
    if &current.status == last {
        Followed::Unchanged
    } else {
        Followed::Status(current.status)
    }
}

/// `GET /api/v1/sessions/{id}/events` of a fleet session: its status now,
/// then each status the lifecycle index records, until the session leaves
/// the index. Coarse on purpose — a session card follows every listed active
/// session, and raising each to its full stream would undo the lifecycle
/// sync's point; the terminal panel raises the one it shows.
pub(crate) fn fleet_session_events(
    upstream: Arc<dyn FleetUpstream>,
    entry: FleetSession,
) -> Sse<SessionSseStream> {
    // Subscribe before reading the current status, so no change in between
    // is missed (a duplicate is filtered by `follow_change`).
    let changes = upstream.session_changes();
    let first = status_event(entry.status.clone());
    let FleetSession {
        server, session_id, ..
    } = entry.clone();
    let state = (changes, upstream, entry.status);
    let follow = futures::stream::unfold(state, move |(mut changes, upstream, last)| {
        let server = server.clone();
        let session_id = session_id.clone();
        async move {
            loop {
                let change = changes.next().await?;
                let followed = follow_change(change, &server, &session_id, &last, || {
                    find_fleet_session(upstream.as_ref(), &session_id)
                        .filter(|entry| entry.server == server)
                });
                match followed {
                    Followed::Unchanged => continue,
                    Followed::Gone => return None,
                    Followed::Status(status) => {
                        let event = status_event(status.clone());
                        return Some((event, (changes, upstream, status)));
                    }
                }
            }
        }
    });
    let stream: SessionSseStream =
        Box::pin(futures::stream::once(async move { first }).chain(follow));
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
}

/// A fleet session's event stream relayed from its server: each frame as
/// the server sent it, its id included, so the daemon's follower holds the
/// server's numbering and resumes by it.
pub(crate) fn relayed_session_events(
    frames: futures::stream::BoxStream<'static, crate::fleet_upstream::FleetEventFrame>,
) -> Sse<SessionSseStream> {
    let stream: SessionSseStream = Box::pin(frames.map(|frame| {
        let mut event = Event::default().data(frame.data);
        if let Some(name) = frame.event {
            event = event.event(name);
        }
        if let Some(id) = frame.id {
            event = event.id(id);
        }
        Ok(event)
    }));
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
}

/// One relayed PTY frame, as the server sent it.
fn pty_event(frame: FleetPtyFrame) -> Result<Event, Infallible> {
    let event = Event::default().data(frame.data);
    Ok(match frame.event {
        Some(name) => event.event(name),
        None => event,
    })
}

/// `GET /api/v1/sessions/{id}/pty` of a fleet session: the server's PTY
/// stream, relayed through an elevation of the session (raised while the
/// stream is open). It ends when the server's does, which for an ended
/// session is after its recorded terminal: the terminal panel's playback.
pub(crate) fn fleet_session_pty(
    upstream: &dyn FleetUpstream,
    entry: &FleetSession,
) -> ServerResult<Sse<SessionSseStream>> {
    let frames = upstream
        .session_pty(&entry.server, &entry.session_id)
        .map_err(ServerError::from)?;
    let stream: SessionSseStream = Box::pin(frames.map(pty_event));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

/// The attach options a terminal WebSocket request asks the server for.
fn terminal_options(query: &TerminalWsQuery) -> FleetTerminalOptions {
    let (cols, rows) = query.viewport();
    FleetTerminalOptions {
        read_only: query.is_observer(),
        backlog: query.backlog.clone(),
        cols,
        rows,
    }
}

/// `GET /api/v1/sessions/{id}/terminal` of a fleet session: open its terminal
/// on its server (raising it to its full stream) and bridge the WebSocket to
/// it. A failure to open is answered before the upgrade, as the server's or
/// the connection's error.
///
/// `auto` is the panel's `mode=auto`. The daemon attaches with the user's own
/// credential for that server, so it asks to type; when that server refuses
/// typing (`403`) it attaches to watch instead and says why in the `hello`.
pub(crate) async fn fleet_terminal_response(
    upstream: &dyn FleetUpstream,
    entry: &FleetSession,
    query: &TerminalWsQuery,
    auto: bool,
    ws: WebSocketUpgrade,
    held: Option<crate::request_activity::ActivityToken>,
) -> ServerResult<Response> {
    let mut options = terminal_options(query);
    let mut reason = None;
    tracing::info!(
        server = %entry.server,
        session_id = %entry.session_id,
        read_only = options.read_only,
        "attaching the local WebUI terminal to a fleet session"
    );
    let terminal =
        match upstream.open_terminal(&entry.server, &entry.session_id, options.clone()).await {
            Ok(terminal) => terminal,
            Err(FleetUpstreamError::Refused { status: 403, .. }) if auto && !options.read_only => {
                options.read_only = true;
                reason = Some(AUTO_READ_ONLY_REASON);
                upstream
                    .open_terminal(&entry.server, &entry.session_id, options.clone())
                    .await
                    .map_err(ServerError::from)?
            }
            Err(error) => return Err(error.into()),
        };
    let can_inject = !options.read_only;
    let binary = query.is_binary_framing();
    let hello = (!binary).then(|| terminal_hello(!can_inject, reason));
    let relay_session = entry.session_id.clone();
    let keepalive = RelayKeepalive::default();
    Ok(ws
        .on_upgrade(move |mut socket| async move {
            // Activity for as long as the relay runs (`crate::request_activity`).
            let _held = held;
            if let Some(hello) = hello {
                if socket.send(hello).await.is_err() {
                    return;
                }
            }
            relay_fleet_terminal(
                socket,
                terminal,
                &relay_session,
                can_inject,
                binary,
                keepalive,
            )
            .await;
        })
        .into_response())
}

/// How the fleet terminal relay tells a live panel from a vanished one.
///
/// A browser that goes away without a close frame or a TCP reset (a laptop
/// that sleeps, a network that drops) leaves a half-open connection: its
/// socket never reads end-of-stream, and an idle session never writes, so
/// without a keepalive the relay — and the session's elevation with it —
/// would be held forever. The daemon therefore pings the panel every
/// [`ping_interval`](Self::ping_interval) (a WebSocket Ping, RFC 6455
/// §5.5.2, <https://www.rfc-editor.org/rfc/rfc6455#section-5.5.2>, which
/// every browser answers with a Pong on its own) and ends the relay once
/// nothing at all, Pong or otherwise, has arrived for
/// [`idle_timeout`](Self::idle_timeout).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RelayKeepalive {
    /// How often the daemon pings the panel.
    pub ping_interval: Duration,
    /// How long the panel may stay silent before the relay ends.
    pub idle_timeout: Duration,
}

impl Default for RelayKeepalive {
    /// A ping every 20 s — well under the idle timeouts of common proxies
    /// and NATs (often 60 s), so it also keeps a quiet path open — and an end
    /// after 45 s of silence: two pings in a row unanswered, with slack for a
    /// slow round trip.
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(45),
        }
    }
}

/// When the panel was last heard from. Shared by reference between the
/// relay's halves, which all run in the relay's own task.
struct Liveness(std::sync::Mutex<tokio::time::Instant>);

impl Liveness {
    fn new() -> Self {
        Self(std::sync::Mutex::new(tokio::time::Instant::now()))
    }

    /// The panel said something (anything, a Pong included).
    fn touch(&self) {
        // A poisoned lock still holds a valid instant; keep using it.
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            tokio::time::Instant::now();
    }

    fn last(&self) -> tokio::time::Instant {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Resolve once the panel has been silent for `timeout`. The deadline
    /// moves with every message, so this sleeps again until it has truly
    /// passed.
    async fn silent_for(&self, timeout: Duration) {
        loop {
            let deadline = self.last() + timeout;
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Pump a terminal WebSocket to a fleet session's session-socket stream.
///
/// Down, each length-prefixed frame becomes one WebSocket message: the frame
/// itself with `framing=binary` (as the remote relay of a session on an
/// enrolled executor sends it), else the JSON envelope the WebUI panel reads
/// (`pty`, `resize`, `exit`; the local relay's rendering). Up, the panel's
/// `input` and `resize` frames (or, with `framing=binary`, whole frames) are
/// written to the stream — never for a read-only viewer, whose input is
/// dropped here as well as by the server. The terminal (and with it the
/// session's elevation) is released when either side ends, or when the panel
/// has been silent past the [`RelayKeepalive`] timeout.
///
/// The downstream loop is the only writer of the WebSocket: it sends the
/// keepalive pings between PTY frames, so the two never race on the sink.
/// The silence watchdog is a third branch of the relay's `select!` rather
/// than a check in that loop, so it ends the relay even while a send to a
/// vanished peer is blocked on a full TCP window.
async fn relay_fleet_terminal(
    socket: WebSocket,
    terminal: FleetTerminal,
    session_id: &str,
    can_inject: bool,
    binary: bool,
    keepalive: RelayKeepalive,
) {
    let FleetTerminal {
        server,
        stream,
        elevation,
    } = terminal;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (mut ws_tx, mut ws_rx) = socket.split();
    // This connection is one of the session's viewers here
    // (specs/WebUI-Terminal-Size.md, TSIZE-AREQ6).
    let (viewer, mut resize_orders) =
        crate::terminal_viewers::shared().join(session_id, can_inject);
    let down_viewer = Arc::clone(&viewer);
    let liveness = Liveness::new();
    let liveness = &liveness;
    let session_writer = &mut writer;

    let downstream = async move {
        let mut carried = Vec::new();
        let mut chunk = vec![0u8; 8192];
        let mut pings = tokio::time::interval_at(
            tokio::time::Instant::now() + keepalive.ping_interval,
            keepalive.ping_interval,
        );
        // A tick missed while a send was blocked is not worth a burst.
        pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            while let Some(frame) = take_leading_frame(&mut carried) {
                if let Some(grid) = frame_grid(&frame) {
                    down_viewer.observe_grid(grid);
                }
                if let Some(message) = downstream_message(frame, binary) {
                    if ws_tx.send(message).await.is_err() {
                        return;
                    }
                }
            }
            // Both branches are cancel-safe: a read that loses the race has
            // consumed nothing, and a tick that loses it fires next time.
            tokio::select! {
                read = reader.read(&mut chunk) => match read {
                    Ok(0) | Err(_) => {
                        let _ = ws_tx.send(WsMessage::Close(None)).await;
                        return;
                    }
                    Ok(n) => carried.extend_from_slice(&chunk[..n]),
                },
                _ = pings.tick() => {
                    if ws_tx.send(WsMessage::Ping(Vec::new())).await.is_err() {
                        return;
                    }
                }
            }
        }
    };

    let upstream = async move {
        loop {
            let frame = tokio::select! {
                message = ws_rx.next() => {
                    let Some(Ok(message)) = message else { break };
                    // Every message is a sign of life: the Pongs
                    // `upstream_step` skips and the viewer's size reports
                    // included.
                    liveness.touch();
                    if let Some(report) = viewer_report(&message, can_inject) {
                        viewer.report(report);
                        continue;
                    }
                    match upstream_step(message, can_inject, binary) {
                        UpstreamStep::Close => break,
                        UpstreamStep::Skip => continue,
                        UpstreamStep::Write(frame) => frame,
                    }
                }
                Some(grid) = resize_orders.recv() => {
                    TaskManagerMessage::PtyResize(grid).to_length_prefixed_bytes()
                }
            };
            if session_writer.write_all(&frame).await.is_err()
                || session_writer.flush().await.is_err()
            {
                break;
            }
        }
    };

    let mut timed_out = false;
    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
        _ = liveness.silent_for(keepalive.idle_timeout) => timed_out = true,
    }
    // However the relay ended, tell the server the follower is gone, as a
    // close from the panel always has. Bounded: a session socket that no
    // longer drains must not hold the elevation released below.
    let _ = tokio::time::timeout(SESSION_SHUTDOWN_TIMEOUT, writer.shutdown()).await;
    drop(elevation);
    if timed_out {
        tracing::info!(
            server = %server,
            idle_timeout_secs = keepalive.idle_timeout.as_secs_f64(),
            "the local WebUI terminal of a fleet session went silent; closing it"
        );
    }
    tracing::info!(server = %server, "the local WebUI terminal of a fleet session closed");
}

/// How long the relay waits for the session socket's write side to shut down
/// once it has ended.
const SESSION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(server: &str, id: &str, status: SessionStatus) -> FleetSession {
        FleetSession {
            server: server.to_string(),
            session_id: id.to_string(),
            executor: Some("exec-1".to_string()),
            status,
            agent: Some("codex".to_string()),
            repo: Some("https://example.invalid/repo.git".to_string()),
            created_at: Some(chrono::Utc::now()),
            updated_at: None,
            ended_at: None,
            origin_front_end: Default::default(),
            host: None,
            title: None,
            description: None,
            handle: None,
            branch: None,
            withheld: Vec::new(),
        }
    }

    #[test]
    fn a_fleet_session_is_listed_with_its_origin_labels() {
        let session = session_from_fleet(&entry("hub", "s1", SessionStatus::Running));
        assert_eq!(session.id, "s1");
        assert_eq!(session.status, SessionStatus::Running);
        assert_eq!(
            session.task.labels.get(TASK_SERVER_LABEL).map(String::as_str),
            Some("hub")
        );
        assert_eq!(
            session.task.labels.get(TASK_EXECUTOR_LABEL).map(String::as_str),
            Some("exec-1")
        );
        assert_eq!(session.agent.agent.software, AgentSoftware::Codex);
        assert_eq!(
            session.agent.model,
            ah_domain_types::model_defaults::provider_model("codex")
        );
        assert_eq!(session.links.events, "/api/v1/sessions/s1/events");

        // The model default comes from the agent's CLI name: `Claude` (the
        // serialized form) would fall through to another provider's default.
        let mut claude = entry("hub", "s3", SessionStatus::Running);
        claude.agent = Some("claude".to_string());
        let session = session_from_fleet(&claude);
        assert_eq!(
            session.agent.model,
            ah_domain_types::model_defaults::provider_model("claude")
        );
        assert_eq!(
            serde_json::to_value(session.agent.agent.software).ok(),
            Some(serde_json::json!("Claude")),
            "the listed agent is serialized as every session's is"
        );

        let mut unplaced = entry("hub", "s2", SessionStatus::Queued);
        unplaced.executor = None;
        unplaced.agent = Some("not-an-agent".to_string());
        let session = session_from_fleet(&unplaced);
        assert!(!session.task.labels.contains_key(TASK_EXECUTOR_LABEL));
        assert_eq!(session.agent.agent.software, AgentSoftware::Claude);
    }

    #[test]
    fn the_list_merge_filters_and_never_lists_a_session_twice() {
        let fleet = vec![
            entry("hub", "running", SessionStatus::Running),
            entry("hub", "done", SessionStatus::Completed),
            entry("hub", "mine", SessionStatus::Running),
        ];
        let all =
            fleet_sessions_for_list(fleet.clone(), &FilterQuery::default(), |id| id == "mine");
        let ids: Vec<&str> = all.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["running", "done"], "a local session is listed once");

        let running = FilterQuery {
            status: Some("RUNNING".to_string()),
            ..Default::default()
        };
        let ids: Vec<String> = fleet_sessions_for_list(fleet.clone(), &running, |_| false)
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(ids, ["running", "mine"]);

        let other_agent = FilterQuery {
            agent: Some("claude".to_string()),
            ..Default::default()
        };
        assert!(fleet_sessions_for_list(fleet.clone(), &other_agent, |_| false).is_empty());

        for scoped in [
            FilterQuery {
                task_id: Some("t".to_string()),
                ..Default::default()
            },
            FilterQuery {
                project_id: Some("p".to_string()),
                ..Default::default()
            },
        ] {
            assert!(
                fleet_sessions_for_list(fleet.clone(), &scoped, |_| false).is_empty(),
                "a task's or project's list has no fleet sessions"
            );
        }
    }

    #[test]
    fn the_events_stream_follows_only_its_session_and_ends_when_it_leaves() {
        let running = SessionStatus::Running;
        let other = entry("hub", "other", SessionStatus::Completed);
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(Box::new(other)),
                "hub",
                "s1",
                &running,
                || None
            ),
            Followed::Unchanged
        );
        let same = entry("hub", "s1", SessionStatus::Running);
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(Box::new(same)),
                "hub",
                "s1",
                &running,
                || None
            ),
            Followed::Unchanged,
            "an unchanged status is not sent again"
        );
        // Hub Hot-Path Performance L9: the session was placed on an
        // executor after it was created; its status did not change, so its
        // card's stream sends nothing.
        let mut placed = entry("hub", "s1", SessionStatus::Running);
        placed.executor = Some("exec-a".to_string());
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(Box::new(placed)),
                "hub",
                "s1",
                &running,
                || None
            ),
            Followed::Unchanged,
            "an executor-only change sends no status"
        );
        let done = entry("hub", "s1", SessionStatus::Completed);
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(Box::new(done.clone())),
                "hub",
                "s1",
                &running,
                || { None }
            ),
            Followed::Status(SessionStatus::Completed)
        );
        let elsewhere = entry("other-name", "s1", SessionStatus::Completed);
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(Box::new(elsewhere)),
                "hub",
                "s1",
                &running,
                || { None }
            ),
            Followed::Unchanged,
            "the same session under another catalog name is another row"
        );
        assert_eq!(
            follow_change(
                FleetSessionChange::Removed {
                    server: "hub".to_string(),
                    session_id: "s1".to_string()
                },
                "hub",
                "s1",
                &running,
                || None
            ),
            Followed::Gone
        );
        assert_eq!(
            follow_change(FleetSessionChange::Rebuilt, "hub", "s1", &running, || Some(
                done.clone()
            )),
            Followed::Status(SessionStatus::Completed)
        );
        assert_eq!(
            follow_change(FleetSessionChange::Rebuilt, "hub", "s1", &running, || None),
            Followed::Gone
        );
    }

    #[test]
    fn two_catalog_names_for_one_server_list_its_session_once() {
        struct Doubled;
        #[async_trait::async_trait]
        impl FleetUpstream for Doubled {
            fn servers(&self) -> Vec<ah_rest_api_contract::FleetServer> {
                Vec::new()
            }
            async fn executors(
                &self,
                server: &str,
            ) -> Result<
                ah_rest_api_contract::ExecutorInventory,
                crate::fleet_upstream::FleetUpstreamError,
            > {
                Err(crate::fleet_upstream::FleetUpstreamError::UnknownServer(
                    server.to_string(),
                ))
            }
            async fn create_task(
                &self,
                server: &str,
                _request: &ah_rest_api_contract::CreateTaskRequest,
            ) -> Result<
                ah_rest_api_contract::CreateTaskResponse,
                crate::fleet_upstream::FleetUpstreamError,
            > {
                Err(crate::fleet_upstream::FleetUpstreamError::UnknownServer(
                    server.to_string(),
                ))
            }
            fn sessions(&self) -> Vec<FleetSession> {
                vec![
                    entry("zeta", "s1", SessionStatus::Running),
                    entry("alpha", "s1", SessionStatus::Running),
                    entry("alpha", "s2", SessionStatus::Running),
                ]
            }
        }
        let rows = fleet_sessions(&Doubled);
        let keys: Vec<(&str, &str)> =
            rows.iter().map(|row| (row.server.as_str(), row.session_id.as_str())).collect();
        assert_eq!(keys, [("alpha", "s1"), ("alpha", "s2")]);
        assert_eq!(
            find_fleet_session(&Doubled, "s1").map(|row| row.server),
            Some("alpha".into())
        );
        assert!(find_fleet_session(&Doubled, "s3").is_none());
    }

    #[test]
    fn a_read_only_panel_sends_nothing_up_the_session_socket() {
        let input = || {
            WsMessage::Text(
                serde_json::json!({"type": "input", "encoding": "base64", "data": "bHMNCg=="})
                    .to_string(),
            )
        };
        let resize = || WsMessage::Text(r#"{"type":"resize","cols":100,"rows":30}"#.to_string());
        let raw = || WsMessage::Binary(vec![0, 0, 0, 1, 7]);

        // Interactive: keystrokes and resizes become session-socket frames.
        assert_eq!(
            upstream_step(input(), true, false),
            UpstreamStep::Write(
                TaskManagerMessage::InjectInput(b"ls\r\n".to_vec()).to_length_prefixed_bytes()
            )
        );
        assert_eq!(
            upstream_step(resize(), true, false),
            UpstreamStep::Write(
                TaskManagerMessage::PtyResize((100, 30)).to_length_prefixed_bytes()
            )
        );
        assert_eq!(
            upstream_step(raw(), true, true),
            UpstreamStep::Write(vec![0, 0, 0, 1, 7])
        );

        // Read-only: the daemon itself drops every input, in either framing,
        // whatever the server would do with it.
        for (message, binary) in [
            (input(), false),
            (resize(), false),
            (raw(), true),
            (input(), true),
        ] {
            assert_eq!(
                upstream_step(message, false, binary),
                UpstreamStep::Skip,
                "an observer's frame never reaches the session"
            );
        }
        assert_eq!(
            upstream_step(WsMessage::Close(None), false, false),
            UpstreamStep::Close,
            "an observer can still close its panel"
        );

        // The other framing is never guessed at.
        assert_eq!(upstream_step(raw(), true, false), UpstreamStep::Skip);
        assert_eq!(upstream_step(input(), true, true), UpstreamStep::Skip);
    }

    #[test]
    fn the_terminal_options_carry_the_read_only_mode_and_viewport() {
        let query = TerminalWsQuery {
            mode: Some("observer".to_string()),
            backlog: Some("screen".to_string()),
            cols: Some(120),
            ..Default::default()
        };
        assert_eq!(
            terminal_options(&query),
            FleetTerminalOptions {
                read_only: true,
                backlog: Some("screen".to_string()),
                cols: 120,
                rows: 24,
            }
        );
        assert!(!terminal_options(&TerminalWsQuery::default()).read_only);
    }

    /// The keepalive the relay tests run with: short enough that a test takes
    /// seconds, long enough that a loaded host still answers a ping in time.
    /// Twenty pings fit in one timeout, and the test runtime (client and
    /// relay share its one thread) may stall for most of 3 s before an
    /// attached panel is wrongly let go.
    const TEST_KEEPALIVE: RelayKeepalive = RelayKeepalive {
        ping_interval: Duration::from_millis(150),
        idle_timeout: Duration::from_secs(3),
    };

    /// A per-test log file: the relay tests record what they saw there and
    /// name it in their failure messages, keeping the console quiet.
    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(test: &str) -> anyhow::Result<Self> {
            let dir = std::env::temp_dir().join("ah-rest-server-fleet-relay-tests");
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("{test}-{}.log", std::process::id()));
            let file = std::fs::File::create(&path)?;
            Ok(Self { path, file })
        }

        fn record(&mut self, line: &str) {
            use std::io::Write as _;
            let _ = writeln!(self.file, "{line}");
        }

        /// Where to look, with the file's size, for a failure message.
        fn hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            format!("log: {} ({size} bytes)", self.path.display())
        }
    }

    /// A relay served on a loopback port over a fake session stream.
    struct ServedRelay {
        /// The terminal WebSocket's URL.
        url: String,
        /// Resolves (with `Err`, the sender being dropped) once the relay
        /// releases the stand-in for the session's elevation lease.
        released: tokio::sync::oneshot::Receiver<()>,
        /// The session's end of the session-socket stream; kept open and
        /// silent, it is an idle session.
        session: tokio::io::DuplexStream,
    }

    async fn serve_relay(keepalive: RelayKeepalive) -> anyhow::Result<ServedRelay> {
        // A session id of its own: the relay joins the process-wide viewer
        // registry, which tests running in parallel share.
        let session_id = format!("keepalive-{}", uuid::Uuid::new_v4());
        let (lease, released) = tokio::sync::oneshot::channel::<()>();
        let (relay_end, session) = tokio::io::duplex(64 * 1024);
        let terminal = FleetTerminal {
            server: "test-server".to_string(),
            stream: Box::new(relay_end),
            elevation: Some(Box::new(lease)),
        };
        let slot = Arc::new(std::sync::Mutex::new(Some(terminal)));
        let app = axum::Router::new().route(
            "/terminal",
            axum::routing::get(move |ws: WebSocketUpgrade| {
                let session_id = session_id.clone();
                let terminal = slot.lock().ok().and_then(|mut slot| slot.take());
                async move {
                    match terminal {
                        Some(terminal) => ws
                            .on_upgrade(move |socket| async move {
                                relay_fleet_terminal(
                                    socket,
                                    terminal,
                                    &session_id,
                                    true,
                                    false,
                                    keepalive,
                                )
                                .await;
                            })
                            .into_response(),
                        None => axum::http::StatusCode::CONFLICT.into_response(),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(ServedRelay {
            url: format!("ws://{address}/terminal"),
            released,
            session,
        })
    }

    /// A panel that went away without closing (a half-open connection: it
    /// neither reads, so never answers a ping, nor writes) is let go once the
    /// keepalive timeout passes: the relay ends, the session socket's write
    /// side is shut down, and the elevation lease is released.
    #[tokio::test]
    async fn a_silent_half_open_panel_releases_the_elevation_after_the_timeout()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("silent_half_open_panel")?;
        let ServedRelay {
            url,
            released,
            mut session,
        } = serve_relay(TEST_KEEPALIVE).await?;
        let opened = tokio::time::Instant::now();
        // Held, never polled: tungstenite answers a ping only when read.
        let (_panel, _) = tokio_tungstenite::connect_async(url.as_str()).await?;
        log.record("panel connected; it will neither read nor write");

        let deadline = TEST_KEEPALIVE.idle_timeout * 10;
        let outcome = tokio::time::timeout(deadline, released).await;
        let elapsed = opened.elapsed();
        log.record(&format!("lease outcome after {elapsed:?}: {outcome:?}"));
        assert!(
            matches!(outcome, Ok(Err(_))),
            "the relay never released the elevation within {deadline:?}; {}",
            log.hint()
        );
        assert!(
            elapsed >= TEST_KEEPALIVE.idle_timeout,
            "the lease went after {elapsed:?}, before the {:?} timeout; {}",
            TEST_KEEPALIVE.idle_timeout,
            log.hint()
        );

        // The server is told the follower is gone: end of stream.
        let mut rest = Vec::new();
        let read = tokio::time::timeout(deadline, session.read_to_end(&mut rest)).await;
        log.record(&format!("session socket read: {read:?}"));
        assert!(
            matches!(read, Ok(Ok(0))),
            "the session socket's write side was not shut down: {read:?}; {}",
            log.hint()
        );
        Ok(())
    }

    /// A panel that keeps answering the daemon's pings (tungstenite answers
    /// on its own while it reads) and says nothing else stays attached well
    /// past the timeout, and is released as soon as it closes.
    #[tokio::test]
    async fn a_panel_that_answers_pings_stays_attached() -> anyhow::Result<()> {
        let mut log = TestLog::new("panel_answers_pings")?;
        let ServedRelay {
            url,
            mut released,
            session: _session,
        } = serve_relay(TEST_KEEPALIVE).await?;
        let (mut panel, _) = tokio_tungstenite::connect_async(url.as_str()).await?;

        let attached_for = TEST_KEEPALIVE.idle_timeout * 2;
        let mut pings = 0usize;
        let mut ended = None;
        let reading = async {
            while let Some(message) = panel.next().await {
                match message {
                    Ok(tungstenite::Message::Ping(_)) => pings += 1,
                    other => {
                        ended = Some(format!("{other:?}"));
                        return;
                    }
                }
            }
            ended = Some("end of stream".to_string());
        };
        let _ = tokio::time::timeout(attached_for, reading).await;
        log.record(&format!(
            "after {attached_for:?}: {pings} pings, ended: {ended:?}"
        ));
        assert_eq!(
            ended,
            None,
            "the relay ended a panel that answered its pings; {}",
            log.hint()
        );
        assert!(
            matches!(
                released.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "the elevation went while the panel was attached; {}",
            log.hint()
        );
        assert!(
            pings >= 3,
            "only {pings} pings in {attached_for:?}; {}",
            log.hint()
        );

        panel.close(None).await?;
        let outcome = tokio::time::timeout(TEST_KEEPALIVE.idle_timeout * 10, released).await;
        log.record(&format!("after close: {outcome:?}"));
        assert!(
            matches!(outcome, Ok(Err(_))),
            "closing the panel did not release the elevation; {}",
            log.hint()
        );
        Ok(())
    }
}
