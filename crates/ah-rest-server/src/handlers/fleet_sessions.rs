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
        id: id.clone(),
        org_id: None,
        project_id: None,
        task: TaskInfo {
            prompt: String::new(),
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
            snapshot_provider: String::new(),
            snapshot_preference: Vec::new(),
            mount_path: String::new(),
            host: Some(entry.server.clone()),
            devcontainer_details: None,
            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: entry.repo.clone(),
            branch: None,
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
        // The lifecycle index carries no launch label. Nothing is withheld in
        // the `withheld` sense either: the index lacks the prompt and the
        // working directory, and the server's own view supplies them.
        description: None,
        withheld: Vec::new(),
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

/// Whether `session` passes the list's status and agent filters.
fn passes_list_filters(session: &Session, filters: &FilterQuery) -> bool {
    filters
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
            entry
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
    Ok(ws
        .on_upgrade(move |mut socket| async move {
            // Activity for as long as the relay runs (`crate::request_activity`).
            let _held = held;
            if let Some(hello) = hello {
                if socket.send(hello).await.is_err() {
                    return;
                }
            }
            relay_fleet_terminal(socket, terminal, &relay_session, can_inject, binary).await;
        })
        .into_response())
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
/// session's elevation) is released when either side ends.
async fn relay_fleet_terminal(
    socket: WebSocket,
    terminal: FleetTerminal,
    session_id: &str,
    can_inject: bool,
    binary: bool,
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

    let downstream = async move {
        let mut carried = Vec::new();
        let mut chunk = vec![0u8; 8192];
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
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => {
                    let _ = ws_tx.send(WsMessage::Close(None)).await;
                    return;
                }
                Ok(n) => carried.extend_from_slice(&chunk[..n]),
            }
        }
    };

    let upstream = async move {
        loop {
            let frame = tokio::select! {
                message = ws_rx.next() => {
                    let Some(Ok(message)) = message else { break };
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
            if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    };

    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
    }
    drop(elevation);
    tracing::info!(server = %server, "the local WebUI terminal of a fleet session closed");
}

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
                FleetSessionChange::Upserted(other),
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
                FleetSessionChange::Upserted(same),
                "hub",
                "s1",
                &running,
                || None
            ),
            Followed::Unchanged,
            "an unchanged status is not sent again"
        );
        let done = entry("hub", "s1", SessionStatus::Completed);
        assert_eq!(
            follow_change(
                FleetSessionChange::Upserted(done.clone()),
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
                FleetSessionChange::Upserted(elsewhere),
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
}
