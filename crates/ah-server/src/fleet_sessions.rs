// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet's sessions as the daemon's REST API serves them to the local
//! WebUI (Self-Hosted-Fleet M15, `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! [`UpstreamBroker`] already holds everything: the lifecycle index of the
//! connected servers' sessions (with each session's origin, M13), the
//! routing table and the terminal opener `ah session attach` uses through the
//! daemon (M13), and the elevation manager that raises a session to its full
//! event and PTY stream while a local surface follows it
//! (Federated-Remote-Daemon M2). This module presents them through
//! [`ah_rest_server::fleet_upstream::FleetUpstream`]: the index and its
//! changes for the merged session list and its live updates, a server's own
//! view of one session, and a session's terminal opened with the session
//! elevated for as long as the terminal is held.

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{ProblemDetails, Session};
use ah_rest_server::fleet_upstream::{
    FleetEventFrame, FleetPtyFrame, FleetSession, FleetSessionChange, FleetTerminal,
    FleetTerminalOptions, FleetUpstreamError,
};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use tokio::sync::broadcast::error::RecvError;

use crate::adaptive_stream::{ElevatedFrame, ElevatedStreamKind, ElevatedSubscription};
use crate::fleet_tasks::upstream_error;
use crate::session_index::{IndexChange, RemoteSessionEntry};
use crate::session_router::SessionRouteReply;
use crate::upstream::{TerminalAttachOptions, UpstreamBroker};

/// An index entry as the REST API sees it.
pub fn fleet_session_of(entry: RemoteSessionEntry) -> FleetSession {
    FleetSession {
        server: entry.server,
        session_id: entry.session_id,
        executor: entry.executor,
        status: entry.status,
        agent: entry.agent,
        repo: entry.repo,
        created_at: entry.created_at,
        updated_at: entry.updated_at,
        ended_at: entry.ended_at,
        origin_front_end: entry.origin_front_end,
        host: entry.host,
        title: entry.title,
        description: entry.description,
        handle: entry.handle,
        branch: entry.branch,
        withheld: entry.withheld,
    }
}

/// An index change as the REST API sees it; `None` for a lagging follower
/// that must re-read (reported as [`FleetSessionChange::Rebuilt`] too).
fn fleet_change_of(change: IndexChange) -> FleetSessionChange {
    match change {
        IndexChange::Upserted { entry, .. } => {
            FleetSessionChange::Upserted(Box::new(fleet_session_of(*entry)))
        }
        IndexChange::Removed { server, session_id } => {
            FleetSessionChange::Removed { server, session_id }
        }
        IndexChange::Resynced { .. } | IndexChange::ServerDropped { .. } => {
            FleetSessionChange::Rebuilt
        }
    }
}

/// A refusal the routing table reported for a terminal attach, as the REST
/// API relays it.
fn refused(server: &str, status: u16, detail: String) -> FleetUpstreamError {
    FleetUpstreamError::Refused {
        server: server.to_string(),
        status,
        problem: Box::new(ProblemDetails {
            problem_type: "about:blank".to_string(),
            title: "The connected server refused the terminal attach".to_string(),
            status: Some(status),
            detail,
            errors: Default::default(),
        }),
    }
}

impl UpstreamBroker {
    /// Every session of the connected servers, from the lifecycle index.
    pub fn fleet_sessions(&self) -> Vec<FleetSession> {
        self.index().sessions().into_iter().map(fleet_session_of).collect()
    }

    /// The index's changes from now on.
    pub fn fleet_session_changes(&self) -> BoxStream<'static, FleetSessionChange> {
        futures_util::stream::unfold(self.index().subscribe(), |mut changes| async move {
            match changes.recv().await {
                Ok(change) => Some((fleet_change_of(change), changes)),
                // Missed changes: the follower re-reads the index.
                Err(RecvError::Lagged(_)) => Some((FleetSessionChange::Rebuilt, changes)),
                Err(RecvError::Closed) => None,
            }
        })
        .boxed()
    }

    /// `server`'s `GET /api/v1/sessions/{id}`, over the pooled connection.
    pub async fn fleet_session(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Session, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .get_session(session_id)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Set `server`'s session `session_id` to `priority` (its
    /// `PATCH /api/v1/sessions/{id}`); the session as the server now has it.
    pub async fn fleet_update_session_priority(
        &self,
        server: &str,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<Session, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .update_session_priority(session_id, priority)
            .await
            .map(|view| view.session)
            .map_err(|error| upstream_error(server, error))
    }

    /// `server`'s history of `session_id` (its
    /// `GET /api/v1/sessions/{id}/events/history`), oldest first, over the
    /// pooled connection: what a Manager on this daemon is shown of a fleet
    /// session (`specs/Manager-Agent.md` § The evaluation scheduler,
    /// "Sessions on other servers").
    pub async fn fleet_session_history(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::SessionEvent>, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .get_session_history_events(session_id, None)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// `server`'s own `GET /api/v1/sessions/{id}/events/history?{query}`
    /// answer, over the pooled connection, as it is: the daemon relays a
    /// fleet session's history page. A session id with characters a path
    /// segment would need escaped is refused as unknown (the index never
    /// holds one), so the relayed path is always the one intended.
    pub async fn fleet_session_history_page(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        if session_id.is_empty()
            || !session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        let client = self.fleet_client(server)?;
        let path = match query.filter(|query| !query.is_empty()) {
            Some(query) => format!("/api/v1/sessions/{session_id}/events/history?{query}"),
            None => format!("/api/v1/sessions/{session_id}/events/history"),
        };
        client
            .get_json::<serde_json::Value>(&path)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// `server`'s own event stream of `session_id`
    /// (`GET /api/v1/sessions/{id}/events?{query}`, with `Last-Event-ID`
    /// when given), over the pooled connection, frame by frame as the server
    /// sends them. A session id a path segment would need escaped is refused
    /// as unknown, as [`Self::fleet_session_history_page`] refuses it.
    pub async fn fleet_session_events(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
        last_event_id: Option<&str>,
    ) -> Result<futures_util::stream::BoxStream<'static, FleetEventFrame>, FleetUpstreamError> {
        if session_id.is_empty()
            || !session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        let client = self.fleet_client(server)?;
        let path = match query.filter(|query| !query.is_empty()) {
            Some(query) => format!("/api/v1/sessions/{session_id}/events?{query}"),
            None => format!("/api/v1/sessions/{session_id}/events"),
        };
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(value) =
            last_event_id.and_then(|id| reqwest::header::HeaderValue::from_str(id).ok())
        {
            headers.insert("last-event-id", value);
        }
        let stream = client
            .open_event_stream_with_headers(&path, headers)
            .await
            .map_err(|error| upstream_error(server, error))?
            // Counted on the server's connection until the relay drops it.
            .holding(
                self.pool()
                    .open_streams()
                    .open(server, crate::open_streams::UpstreamStreamKind::FleetEvents),
            );
        let frames = futures_util::stream::unfold(stream, |mut stream| async move {
            loop {
                match stream.next().await? {
                    Ok(ah_rest_client::event_stream::SseItem::Event(event)) => {
                        let frame = FleetEventFrame {
                            event: event.event,
                            id: event.id,
                            data: event.data,
                        };
                        return Some((frame, stream));
                    }
                    Ok(ah_rest_client::event_stream::SseItem::Comment(_)) => continue,
                    Err(_) => return None,
                }
            }
        });
        Ok(Box::pin(frames))
    }

    /// Claim `item_id` on `server` for `claimant` (its
    /// `POST /api/v1/inbox/items/{itemId}/claim`): the claim is taken on the
    /// server that owns the item.
    pub async fn fleet_claim_item(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<ah_rest_api_contract::InboxClaimOutcome, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .claim_inbox_item(item_id, claimant)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Release `claimant`'s claim on `item_id` on `server` (its
    /// `DELETE /api/v1/inbox/items/{itemId}/claim`).
    pub async fn fleet_release_item_claim(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<(), FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .release_inbox_item_claim(item_id, claimant)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Stop the Manager's activity on `item_id` on `server`, for the user
    /// (its `POST /api/v1/inbox/items/{itemId}/stop-manager`), over the
    /// pooled connection; the server's refusal is relayed.
    pub async fn fleet_stop_manager(
        &self,
        server: &str,
        item_id: &str,
    ) -> Result<ah_rest_api_contract::InboxManagerStopped, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .stop_inbox_item_manager(item_id)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Send `server` a Manager's decision about its session `session_id` (its
    /// `POST /api/v1/sessions/{id}/manager-decision`) over the pooled
    /// connection, with the catalog entry's credential: the owner checks the
    /// claim, the wait and the session's consent, and delivers
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on
    /// other servers").
    pub async fn fleet_deliver_manager_decision(
        &self,
        server: &str,
        session_id: &str,
        delivery: &ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> Result<ah_rest_api_contract::ManagerDecisionAnswer, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .deliver_manager_decision(session_id, delivery)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Send `server` a message for its session `session_id` (its
    /// `POST /api/v1/sessions/{id}/prompt`) over the pooled connection: a
    /// prompt the daemon was sent for a fleet session
    /// (`specs/REST-Service/API.md` § Send Prompt to Existing Session).
    pub async fn fleet_prompt_session(
        &self,
        server: &str,
        session_id: &str,
        request: &ah_rest_api_contract::SessionPromptRequest,
    ) -> Result<ah_rest_api_contract::SessionPromptResponse, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .prompt_session(session_id, request)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Answer the question `server`'s session `session_id` holds under
    /// `request_id` (its `POST /api/v1/sessions/{id}/feedback/{request}/respond`)
    /// over the pooled connection: an answer the daemon was sent for a fleet
    /// session's inbox item.
    pub async fn fleet_respond_to_question(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .respond_to_session_question(session_id, request_id, request)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Change the tags of the feedback request `request_id` that `server`'s
    /// session `session_id` raised, on that server, as the daemon's tags route
    /// forwards a fleet session's change (`specs/Agent-Feedback.md` § Tags).
    pub async fn fleet_set_question_tags(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        change: &ah_rest_api_contract::FeedbackTagsChange,
    ) -> Result<ah_rest_api_contract::FeedbackTagsResponse, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .set_session_feedback_tags(session_id, request_id, change)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// Follow `server`'s PTY stream of `session_id` through an elevation of
    /// the session: its PTY frames, until the elevation ends (the session's
    /// streams ended, or the server does not know it). The elevation lease
    /// lives in the stream, so dropping the stream lowers the session again.
    pub fn fleet_session_pty(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<BoxStream<'static, FleetPtyFrame>, FleetUpstreamError> {
        let subscription = self.streams().subscribe_on(server, session_id).map_err(|error| {
            FleetUpstreamError::Unavailable {
                server: server.to_string(),
                detail: error.to_string(),
            }
        })?;
        Ok(futures_util::stream::unfold(subscription, next_pty_frame).boxed())
    }

    /// Open the terminal of `session_id` on `server` through the daemon's
    /// terminal opener, with the session elevated to its full stream (an
    /// elevation lease held by the returned terminal; it is released, and the
    /// session downgraded when nothing else follows it, if the open fails or
    /// once the terminal is dropped).
    pub async fn open_fleet_terminal(
        &self,
        server: &str,
        session_id: &str,
        options: FleetTerminalOptions,
    ) -> Result<FleetTerminal, FleetUpstreamError> {
        let elevation = self.streams().subscribe_on(server, session_id).map_err(|error| {
            FleetUpstreamError::Unavailable {
                server: server.to_string(),
                detail: error.to_string(),
            }
        })?;
        let attach = TerminalAttachOptions {
            read_only: options.read_only,
            backlog: options.backlog,
            cols: options.cols,
            rows: options.rows,
        };
        let unavailable = |detail: String| FleetUpstreamError::Unavailable {
            server: server.to_string(),
            detail,
        };
        let (reply, stream) = self
            .open_terminal(session_id, Some(server), attach)
            .await
            .map_err(unavailable)?;
        match (reply, stream) {
            (SessionRouteReply::Remote { server, .. }, Some(stream)) => Ok(FleetTerminal {
                server,
                stream,
                elevation: Some(Box::new(elevation)),
            }),
            (
                SessionRouteReply::RemoteFailed {
                    status: Some(status),
                    error,
                    ..
                },
                _,
            ) => Err(refused(server, status, error)),
            (SessionRouteReply::RemoteFailed { error, .. }, _) => Err(unavailable(error)),
            (SessionRouteReply::ServerOffline { .. }, _) => {
                Err(unavailable("it is not online".to_string()))
            }
            (reply, _) => Err(unavailable(format!(
                "the terminal could not be attached ({})",
                serde_json::to_value(&reply)
                    .ok()
                    .and_then(|value| value
                        .get("route")
                        .and_then(|r| r.as_str())
                        .map(str::to_string))
                    .unwrap_or_else(|| "unknown".to_string())
            ))),
        }
    }
}

/// The next PTY frame of an elevated session, skipping its other frames.
async fn next_pty_frame(
    mut subscription: ElevatedSubscription,
) -> Option<(FleetPtyFrame, ElevatedSubscription)> {
    loop {
        match subscription.recv().await {
            Ok(frame) => match pty_frame_of(frame) {
                PtyStep::Frame(frame) => return Some((frame, subscription)),
                PtyStep::Skip => continue,
                PtyStep::End => return None,
            },
            // Frames lost to a slow reader: the terminal repaints from what
            // follows.
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return None,
        }
    }
}

/// What a PTY follower does with one elevated frame.
#[derive(Debug, PartialEq)]
enum PtyStep {
    Frame(FleetPtyFrame),
    Skip,
    End,
}

fn pty_frame_of(frame: ElevatedFrame) -> PtyStep {
    match frame {
        ElevatedFrame::Event {
            stream: ElevatedStreamKind::Pty,
            event,
            data,
            ..
        } => PtyStep::Frame(FleetPtyFrame { event, data }),
        ElevatedFrame::Ended { .. } => PtyStep::End,
        // The event stream's frames, and the elevation's own
        // `connected`/`interrupted` notices (a reconnect restarts the PTY
        // stream with the server's backlog, which repaints).
        ElevatedFrame::Event { .. }
        | ElevatedFrame::Connected { .. }
        | ElevatedFrame::Interrupted { .. } => PtyStep::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionStatus;

    fn entry(server: &str, id: &str) -> RemoteSessionEntry {
        RemoteSessionEntry {
            session_id: id.to_string(),
            server: server.to_string(),
            status: SessionStatus::Running,
            agent: Some("claude".to_string()),
            repo: None,
            created_at: None,
            updated_at: None,
            ended_at: None,
            executor: Some("exec-a".to_string()),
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
    fn a_pty_follower_takes_only_pty_frames_and_ends_with_the_elevation() {
        let pty = ElevatedFrame::Event {
            stream: ElevatedStreamKind::Pty,
            event: Some("pty".to_string()),
            id: None,
            data: "{}".to_string(),
        };
        assert_eq!(
            pty_frame_of(pty),
            PtyStep::Frame(FleetPtyFrame {
                event: Some("pty".to_string()),
                data: "{}".to_string()
            })
        );
        let event = ElevatedFrame::Event {
            stream: ElevatedStreamKind::Events,
            event: Some("session".to_string()),
            id: Some("3".to_string()),
            data: "{}".to_string(),
        };
        assert_eq!(pty_frame_of(event), PtyStep::Skip);
        assert_eq!(
            pty_frame_of(ElevatedFrame::Connected {
                resumed: true,
                pty: true
            }),
            PtyStep::Skip
        );
        assert_eq!(
            pty_frame_of(ElevatedFrame::Ended { reason: None }),
            PtyStep::End
        );
    }

    #[test]
    fn index_changes_reach_the_rest_api_with_the_origin() {
        let upserted = fleet_change_of(IndexChange::Upserted {
            entry: Box::new(entry("hub", "s1")),
            kind: None,
        });
        let FleetSessionChange::Upserted(session) = upserted else {
            panic!("an upsert stays an upsert: {upserted:?}");
        };
        assert_eq!(session.server, "hub");
        assert_eq!(session.session_id, "s1");
        assert_eq!(session.executor.as_deref(), Some("exec-a"));
        assert_eq!(
            fleet_change_of(IndexChange::Removed {
                server: "hub".to_string(),
                session_id: "s1".to_string(),
            }),
            FleetSessionChange::Removed {
                server: "hub".to_string(),
                session_id: "s1".to_string(),
            }
        );
        for bulk in [
            IndexChange::Resynced {
                server: "hub".to_string(),
                sessions: 3,
            },
            IndexChange::ServerDropped {
                server: "hub".to_string(),
            },
        ] {
            assert_eq!(fleet_change_of(bulk), FleetSessionChange::Rebuilt);
        }
    }
}
