// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/session-lifecycle/events`: the coarse session lifecycle feed
//! (Federated-Remote-Daemon M2; frames, cursor and resync rules in
//! [`ah_rest_api_contract::session_lifecycle`], source in
//! [`crate::session_lifecycle`]).
//!
//! The feed is scoped like the session list (`GET /api/v1/sessions`): the
//! caller sees the changes of its organization's sessions (plus unscoped
//! ones in single-user mode), and a caller acting in a team sees org-level
//! sessions and its own team's, never another team's.
//!
//! Each `lifecycle` frame names the enrolled executor the session runs on
//! (`executor`), as `GET /api/v1/sessions/{id}/info` reports its
//! `executorId`, so a federated daemon learns a session's origin from the
//! coarse feed alone (Self-Hosted-Fleet.md §3.8). The journal names it when
//! a record is published (Hub Hot-Path Performance L9), from an index the
//! writes that decide it keep current (the router's routes, this process's
//! placements), so a frame costs no lookup. A session placed after it was
//! created gets a `session_status_changed` record with its status unchanged
//! and the new executor, so a follower still learns where it runs now. Only
//! where the index cannot see every such write (a hosted gateway, whose
//! routes another process writes) is a record published without an
//! executor looked up when it is sent, as before.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::{
    SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT, SESSION_LIFECYCLE_RESYNC_SSE_EVENT,
    SESSION_LIFECYCLE_SSE_EVENT, SessionLifecycleCaughtUp, SessionLifecycleKind,
    SessionLifecycleResync, SessionLifecycleResyncReason,
};
use axum::{
    Extension,
    extract::{Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures::stream;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::handlers::sessions::SessionSseStream;
use crate::models::org_matches_tenant;
use crate::session_lifecycle::{
    LifecycleRecord, SessionLifecycleJournal, SubscriptionStart, TeamScope,
};
use crate::state::AppState;

/// Stream the caller's session lifecycle changes (see the module docs).
///
/// The resume cursor is `?after=` (or `?from=`), else the `Last-Event-ID`
/// header; an explicit query parameter wins, as on the session event stream.
pub async fn stream_session_lifecycle(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> ServerResult<Sse<SessionSseStream>> {
    let journal = state.session_store.session_lifecycle().ok_or_else(|| {
        ServerError::NotImplemented("this server's session store keeps no lifecycle feed".into())
    })?;
    let after = query.get("after").or_else(|| query.get("from")).cloned().or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    });
    let scope = FeedScope {
        tenant: tenant_ctx.clone(),
        state: state.clone(),
        org_id: tenant_ctx.org_id().as_ref().to_string(),
        team: team_ctx.team().map(|team| team.as_str().to_string()),
        allow_unscoped: matches!(state.config.deployment_mode, DeploymentMode::SingleUser),
        team_scopes: HashMap::new(),
    };
    let feed = Feed::start(journal, after.as_deref(), scope);
    let frames: SessionSseStream = Box::pin(stream::unfold(feed, |mut feed| async move {
        feed.next_frame().await.map(|frame| (Ok::<Event, Infallible>(frame), feed))
    }));
    Ok(Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

/// Who is reading, and what they may see.
struct FeedScope {
    /// The caller's tenant, under which a session's executor route is read.
    tenant: TenantContext,
    state: AppState,
    org_id: String,
    team: Option<String>,
    allow_unscoped: bool,
    /// Team scopes looked up for records that carried none, by session.
    team_scopes: HashMap<String, bool>,
}

impl FeedScope {
    /// The enrolled executor `session_id` runs on, if any.
    async fn executor_of(&self, session_id: &str) -> Option<String> {
        crate::handlers::sessions::session_executor_id(&self.state, &self.tenant, session_id).await
    }

    async fn may_see(&mut self, record: &LifecycleRecord) -> bool {
        if !org_matches_tenant(record.org_id.as_deref(), &self.org_id, self.allow_unscoped) {
            return false;
        }
        let Some(team) = self.team.clone() else {
            // The org-level view sees every session of the organization.
            return true;
        };
        let scope: TeamScope = match &record.team {
            Some(scope) => Some(scope.clone()),
            None => {
                let session_id = &record.event.session_id;
                if let Some(visible) = self.team_scopes.get(session_id) {
                    return *visible;
                }
                // Fail closed: a scope the store cannot state hides the record.
                self.state
                    .session_store
                    .session_team_scope_for_tenant(session_id, &self.org_id, self.allow_unscoped)
                    .await
                    .ok()
                    .flatten()
            }
        };
        let visible = match scope {
            Some(None) => true,
            Some(Some(owner)) => owner == team,
            None => false,
        };
        if record.team.is_none() {
            self.team_scopes.insert(record.event.session_id.clone(), visible);
        }
        visible
    }
}

/// One subscriber's position in the journal.
struct Feed {
    journal: SessionLifecycleJournal,
    scope: FeedScope,
    live: broadcast::Receiver<Arc<LifecycleRecord>>,
    /// Records to examine (and send when visible) before reading live ones.
    queued: VecDeque<Arc<LifecycleRecord>>,
    /// While the replay after the caller's cursor drains: how many visible
    /// records it sent. When the queue empties, `caught_up` is sent.
    replay: Option<u64>,
    /// A `resync` frame to send before anything else.
    pending: Option<Event>,
    /// The last sequence number covered: live records at or below it were
    /// already queued (or replayed), so they are skipped.
    covered: u64,
}

impl Feed {
    fn start(journal: SessionLifecycleJournal, after: Option<&str>, scope: FeedScope) -> Self {
        let subscription = journal.subscribe(after);
        let head = subscription.head;
        let (queued, replay, pending) = match subscription.start {
            SubscriptionStart::Replay(records) => (VecDeque::from(records), Some(0), None),
            SubscriptionStart::Resync(reason) => (
                VecDeque::new(),
                None,
                Some(resync_frame(journal.cursor(head), reason)),
            ),
        };
        Self {
            journal,
            scope,
            live: subscription.live,
            queued,
            replay,
            pending,
            covered: head,
        }
    }

    /// The next frame to send; `None` ends the stream (the journal is gone).
    async fn next_frame(&mut self) -> Option<Event> {
        loop {
            if let Some(frame) = self.pending.take() {
                return Some(frame);
            }
            if let Some(record) = self.queued.pop_front() {
                if self.scope.may_see(&record).await {
                    if let Some(replayed) = self.replay.as_mut() {
                        *replayed += 1;
                    }
                    // A removed session has no route left to report.
                    let executor = if record.event.kind == SessionLifecycleKind::SessionRemoved {
                        None
                    } else if record.event.executor.is_some() || self.journal.executors_complete() {
                        record.event.executor.clone()
                    } else {
                        self.scope.executor_of(&record.event.session_id).await
                    };
                    let host = crate::handlers::fleet_sessions::local_host(&self.scope.state);
                    return Some(lifecycle_frame(&self.journal, &record, executor, host));
                }
                continue;
            }
            if let Some(replayed) = self.replay.take() {
                return Some(json_frame(
                    SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT,
                    &SessionLifecycleCaughtUp {
                        cursor: self.journal.cursor(self.covered),
                        replayed,
                    },
                ));
            }
            match self.live.recv().await {
                Ok(record) => {
                    if record.seq > self.covered {
                        self.covered = record.seq;
                        self.queued.push_back(record);
                    }
                }
                // Fell behind the live channel: recover from the replay
                // window when it still holds everything missed, else resync.
                Err(RecvError::Lagged(_)) => match self.journal.replay_after(self.covered) {
                    Some(records) => {
                        if let Some(last) = records.last() {
                            self.covered = last.seq;
                        }
                        self.queued.extend(records);
                    }
                    None => {
                        let head = self.journal.head();
                        self.covered = head;
                        self.pending = Some(resync_frame(
                            self.journal.cursor(head),
                            SessionLifecycleResyncReason::Lagged,
                        ));
                    }
                },
                Err(RecvError::Closed) => return None,
            }
        }
    }
}

fn lifecycle_frame(
    journal: &SessionLifecycleJournal,
    record: &LifecycleRecord,
    executor: Option<String>,
    local_host: Option<String>,
) -> Event {
    let mut event = record.event.clone();
    event.executor = executor;
    // On the workstation's daemon, a change without a host is one of its own
    // sessions, which runs here (a relayed fleet session always names one).
    if event.host.is_none() {
        event.host = local_host;
    }
    json_frame(SESSION_LIFECYCLE_SSE_EVENT, &event).id(journal.cursor(record.seq))
}

fn resync_frame(cursor: String, reason: SessionLifecycleResyncReason) -> Event {
    // Each resync makes a daemon read the whole session list
    // (REST-Service/API.md HPA-AREQ4): counted by reason, as it is sent.
    ah_hub_metrics::hub()
        .lifecycle_feed_resyncs_total
        .with(&[resync_reason_label(reason)])
        .inc();
    json_frame(
        SESSION_LIFECYCLE_RESYNC_SSE_EVENT,
        &SessionLifecycleResync { cursor, reason },
    )
}

/// The `reason` label of `ah_hub_lifecycle_feed_resyncs_total`: the reason's
/// wire name (`SessionLifecycleResyncReason` is `snake_case` on the wire).
fn resync_reason_label(reason: SessionLifecycleResyncReason) -> &'static str {
    match reason {
        SessionLifecycleResyncReason::NoCursor => "no_cursor",
        SessionLifecycleResyncReason::InvalidCursor => "invalid_cursor",
        SessionLifecycleResyncReason::UnknownEpoch => "unknown_epoch",
        SessionLifecycleResyncReason::CursorExpired => "cursor_expired",
        SessionLifecycleResyncReason::Lagged => "lagged",
    }
}

fn json_frame(event: &str, payload: &impl serde::Serialize) -> Event {
    // These payloads are plain structs of strings, enums and timestamps;
    // serialization cannot fail, and an empty object is the safe fallback.
    let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    Event::default().event(event).data(data)
}
