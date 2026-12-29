// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/inbox/events`: the inbox's change stream (Hub Hot-Path
//! Performance HHP-M3; `specs/REST-Service/API.md` § Inbox, "The inbox
//! stream"). Readers that polled `GET /api/v1/inbox` (the WebUI on every list
//! change, the TUI, every evaluation scheduler every 15 s) read it once and
//! then only when this stream says the inbox changed.
//!
//! A connection reads the caller's inbox (scoped and filtered as
//! `GET /api/v1/inbox`) when something that can change it happens, and sends
//! a [`InboxChanged`] frame when the items, their order or their claims
//! differ from what it last saw. The signals:
//!
//! - the inbox tracker's change signal ([`crate::inbox::InboxTracker::change_signal`]):
//!   an event that can change what a session waits on, a recording's fold,
//!   the backfill, a claim taken or released;
//! - the session lifecycle feed: a session's status changed, it was created
//!   or deleted;
//! - a rough note stored, reviewed or deleted (the same change signal), which
//!   adds or removes the caller's `unreviewed_note` items;
//! - time: the inbox's `nextChangeAt`, a claim's lapse, and at the latest
//!   every [`SAFETY_INTERVAL`] (a signal can fall between two waits).
//!
//! Signals are coalesced for [`COALESCE`] and a connection reads the inbox
//! at most once per [`MIN_INTERVAL`]: a burst of appends costs one read. The
//! read itself costs the waiting items, not the history (`crate::inbox`,
//! `crate::roster`). The stream keeps no history of a caller's inbox, so
//! every (re)connection starts with a [`InboxResync`].
//!
//! Every move of one of the caller's inbox cursors (FES-M13,
//! [`crate::inbox_cursors`]) is sent at once as a `changed` frame with reason
//! `cursor`, apart from the reads above, so a front-end showing the cursor's
//! item follows a move made in another without waiting for a coalesced read.
//!
//! The stream covers this server's own items. A daemon that merges its
//! fleet's inboxes into `GET /api/v1/inbox` does not watch its servers here:
//! each server's own stream does.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::{
    FilterQuery, INBOX_CHANGED_SSE_EVENT, INBOX_RESYNC_SSE_EVENT, InboxChangeReason, InboxChanged,
    InboxResync, InboxResyncReason,
};
use axum::{
    Extension,
    extract::{Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use chrono::{DateTime, Utc};
use futures::stream;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::handlers::inbox::InboxQuery;
use crate::handlers::sessions::SessionSseStream;
use crate::inbox_cursors::CursorMove;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// How long signals are gathered before the inbox is read.
pub const COALESCE: Duration = Duration::from_millis(250);
/// The least time between two reads of one connection's inbox.
pub const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// The most time between two reads of one connection's inbox.
pub const SAFETY_INTERVAL: Duration = Duration::from_secs(30);
/// How often the connection says it is alive between frames.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The stream's epoch: one per server process.
fn epoch() -> &'static str {
    static EPOCH: OnceLock<String> = OnceLock::new();
    EPOCH.get_or_init(|| uuid::Uuid::new_v4().simple().to_string()[..16].to_string())
}

#[utoipa::path(
    get,
    path = "/api/v1/inbox/events",
    params(InboxQuery),
    responses(
        (status = 200, description = "A `resync` frame, then a `changed` frame whenever the caller's inbox changes (Server-Sent Events)", content_type = "text/event-stream")
    ),
    tag = "sessions"
)]
/// Stream the changes of the caller's inbox (module docs).
pub async fn stream_inbox_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Query(scope): Query<InboxQuery>,
    headers: HeaderMap,
) -> ServerResult<Sse<SessionSseStream>> {
    let reconnected = headers.contains_key("last-event-id");
    let feed = InboxFeed {
        // Subscribed before the first read, so no move after the `resync`
        // the reader reads its cursor on is missed.
        cursor_moves: Some(state.inbox.cursor_moves().subscribe()),
        cursor_owner: crate::inbox_cursors::cursor_owner(principal.as_deref()),
        lifecycle: state
            .session_store
            .session_lifecycle()
            .map(|journal| journal.subscribe(Some(&journal.cursor(journal.head()))).live),
        changed: {
            // A call's verdict kept or answered changes the caller's
            // `call_verdict` items: the voice engine wakes this signal too.
            state.voice_rings.engine.attach_change_signal(state.inbox.change_signal());
            state.inbox.change_signal()
        },
        org_id: tenant_ctx.org_id().as_ref().to_string(),
        team: team_ctx.team().map(|team| team.as_str().to_string()),
        allow_unscoped: matches!(state.config.deployment_mode, DeploymentMode::SingleUser),
        notes: crate::inbox::NoteReader {
            caller: crate::handlers::voice_notes::note_caller(&state, principal.as_deref()),
        },
        filters: FilterQuery {
            org_id: scope.org_id,
            project_id: scope.project_id,
            ..FilterQuery::default()
        },
        state,
        seq: 0,
        seen: None,
        started: false,
        reconnected,
        failing: false,
        signalled: false,
        last_read: None,
        wake_at: Instant::now() + SAFETY_INTERVAL,
    };
    let frames: SessionSseStream = Box::pin(stream::unfold(feed, |mut feed| async move {
        let frame = feed.next_frame().await;
        Some((Ok::<Event, Infallible>(frame), feed))
    }));
    Ok(Sse::new(frames).keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive")))
}

/// What a connection last saw of its inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The items in order.
    pub(crate) order: Vec<String>,
    /// Each item's claim: claimant and lapse, in Unix milliseconds.
    pub(crate) claims: BTreeMap<String, Option<(String, u64)>>,
    pub(crate) next_change_at: Option<DateTime<Utc>>,
    /// Each item's tags (`specs/Agent-Feedback.md` § Tags): a change to an
    /// item's content the reader must re-read for, reported as `rank` (an
    /// item's content changed). Only items with tags are listed.
    pub(crate) tags: BTreeMap<String, Vec<String>>,
}

/// The frame telling `before`'s reader what `after` changed, if anything.
pub(crate) fn diff(before: &Seen, after: &Seen, epoch: &str, seq: u64) -> Option<InboxChanged> {
    let entered = after
        .order
        .iter()
        .filter(|id| !before.claims.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>();
    let left = before
        .order
        .iter()
        .filter(|id| !after.claims.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>();
    let claims = after
        .claims
        .iter()
        .filter(|(id, claim)| before.claims.get(*id).is_some_and(|before| before != *claim))
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let kept_order = |seen: &Seen, other: &Seen| {
        seen.order
            .iter()
            .filter(|id| other.claims.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>()
    };
    let reordered = kept_order(before, after) != kept_order(after, before);
    let mut reasons = Vec::new();
    if !entered.is_empty() {
        reasons.push(InboxChangeReason::Entered);
    }
    if !left.is_empty() {
        reasons.push(InboxChangeReason::Left);
    }
    if !claims.is_empty() {
        reasons.push(InboxChangeReason::Claim);
    }
    // An item both reads list whose tags changed: its content changed.
    let retagged = after
        .order
        .iter()
        .any(|id| before.claims.contains_key(id) && before.tags.get(id) != after.tags.get(id));
    if reordered || retagged || before.next_change_at != after.next_change_at {
        reasons.push(InboxChangeReason::Rank);
    }
    (!reasons.is_empty()).then(|| InboxChanged {
        epoch: epoch.to_string(),
        seq,
        entered,
        left,
        claims,
        reasons,
        next_change_at: after.next_change_at,
        cursors: Vec::new(),
    })
}

struct InboxFeed {
    state: AppState,
    filters: FilterQuery,
    org_id: String,
    team: Option<String>,
    allow_unscoped: bool,
    /// Whose unreviewed notes the caller's inbox lists.
    notes: crate::inbox::NoteReader,
    changed: Arc<tokio::sync::Notify>,
    lifecycle:
        Option<tokio::sync::broadcast::Receiver<Arc<crate::session_lifecycle::LifecycleRecord>>>,
    /// Every cursor move of this server; the connection sends its caller's.
    cursor_moves: Option<tokio::sync::broadcast::Receiver<Arc<CursorMove>>>,
    /// The caller's cursor owner ([`crate::inbox_cursors::cursor_owner`]).
    cursor_owner: String,
    seq: u64,
    /// What the connection last told its reader about (`None`: nothing yet,
    /// or the last read failed).
    seen: Option<Seen>,
    started: bool,
    reconnected: bool,
    /// Whether the last read failed (logged once until one succeeds).
    failing: bool,
    /// Whether a signal arrived since the last read.
    signalled: bool,
    last_read: Option<Instant>,
    /// When to read without a signal: `nextChangeAt`, a claim's lapse, or
    /// [`SAFETY_INTERVAL`] after the last read.
    wake_at: Instant,
}

impl InboxFeed {
    async fn next_frame(&mut self) -> Event {
        loop {
            // Registered before the read, so a signal during it is not lost.
            let changed = Arc::clone(&self.changed);
            let notified = changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if !self.started || self.signalled || Instant::now() >= self.wake_at {
                if let Some(frame) = self.read().await {
                    return frame;
                }
            }
            tokio::select! {
                () = &mut notified => self.signalled = true,
                received = recv_lifecycle(&mut self.lifecycle) => match received {
                    Ok(_) | Err(RecvError::Lagged(_)) => self.signalled = true,
                    Err(RecvError::Closed) => self.lifecycle = None,
                },
                received = recv_broadcast(&mut self.cursor_moves) => match received {
                    Ok(moved) => {
                        if let Some(frame) = self.cursor_frame(&moved) {
                            return frame;
                        }
                    }
                    // Moves were missed: the next read starts the reader
                    // over with a `resync`, on which it reads its cursor.
                    Err(RecvError::Lagged(_)) => {
                        self.seen = None;
                        self.signalled = true;
                    }
                    Err(RecvError::Closed) => self.cursor_moves = None,
                },
                () = tokio::time::sleep_until(self.wake_at) => {}
            }
            if self.signalled {
                // Gather the burst, and keep to the reads' least interval.
                let earliest = self.last_read.map_or_else(Instant::now, |last| last + MIN_INTERVAL);
                tokio::time::sleep_until(earliest.max(Instant::now() + COALESCE)).await;
            }
        }
    }

    /// Read the inbox and return the frame its change makes, if any.
    async fn read(&mut self) -> Option<Event> {
        self.signalled = false;
        self.last_read = Some(Instant::now());
        self.wake_at = Instant::now() + SAFETY_INTERVAL;
        let inbox = match crate::inbox::caller_inbox_for(
            &self.state,
            &self.filters,
            &self.org_id,
            self.team.as_deref(),
            self.allow_unscoped,
            Some(&self.notes),
        )
        .await
        {
            Ok(inbox) => inbox,
            Err(error) => {
                if !self.failing {
                    tracing::warn!("inbox stream: the inbox could not be read: {error:#}");
                }
                self.failing = true;
                self.seen = None;
                // The reader is not told: it will be, with a resync, once a
                // read succeeds. Until then its own inbox read fails as this
                // one did.
                return None;
            }
        };
        let now_ms = u64::try_from(self.state.cache_warmth.clock().now().timestamp_millis())
            .unwrap_or_default();
        let claims = inbox
            .items
            .iter()
            .map(|item| {
                let claim = self
                    .state
                    .config
                    .inbox_claims
                    .holder(&item.id, now_ms)
                    .map(|claim| (claim.claimant, claim.expires_at_ms));
                (item.id.clone(), claim)
            })
            .collect::<BTreeMap<_, _>>();
        // Wake again when the order changes by itself or a claim lapses.
        let deadlines = inbox.next_change_at.map(|at| at.timestamp_millis()).into_iter().chain(
            claims
                .values()
                .flatten()
                .map(|(_, lapse)| i64::try_from(*lapse).unwrap_or(i64::MAX)),
        );
        if let Some(next_ms) = deadlines.min() {
            let wait_ms = next_ms.saturating_sub(i64::try_from(now_ms).unwrap_or(i64::MAX)).max(0);
            let wait = Duration::from_millis(u64::try_from(wait_ms).unwrap_or(u64::MAX));
            self.wake_at = self.wake_at.min(Instant::now() + wait);
        }
        let seen = Seen {
            order: inbox.items.iter().map(|item| item.id.clone()).collect(),
            claims,
            next_change_at: inbox.next_change_at,
            tags: inbox
                .items
                .iter()
                .filter(|item| !item.tags.is_empty())
                .map(|item| (item.id.clone(), item.tags.clone()))
                .collect(),
        };
        let previous = self.seen.replace(seen.clone());
        let recovered = std::mem::replace(&mut self.failing, false);
        if !self.started || previous.is_none() {
            let reason = if recovered {
                InboxResyncReason::Recovered
            } else if self.reconnected {
                InboxResyncReason::Reconnected
            } else {
                InboxResyncReason::Connected
            };
            self.started = true;
            return Some(self.frame(INBOX_RESYNC_SSE_EVENT, |epoch, seq| {
                serde_json::to_string(&InboxResync {
                    epoch,
                    seq,
                    reason,
                    next_change_at: seen.next_change_at,
                })
            }));
        }
        let previous = previous?;
        let seq = self.seq + 1;
        let changed = diff(&previous, &seen, epoch(), seq)?;
        Some(self.frame(INBOX_CHANGED_SSE_EVENT, |_, _| {
            serde_json::to_string(&changed)
        }))
    }

    /// The `changed` frame announcing `moved`, when it is a move of the
    /// caller's cursors in the caller's organization. Before the stream's
    /// `resync` nothing is sent: the reader reads its cursor on that frame.
    fn cursor_frame(&mut self, moved: &CursorMove) -> Option<Event> {
        if !self.started || moved.org_id != self.org_id || moved.owner_user_id != self.cursor_owner
        {
            return None;
        }
        let position = moved.position.clone();
        let next_change_at = self.seen.as_ref().and_then(|seen| seen.next_change_at);
        Some(self.frame(INBOX_CHANGED_SSE_EVENT, |epoch, seq| {
            serde_json::to_string(&InboxChanged {
                epoch,
                seq,
                entered: Vec::new(),
                left: Vec::new(),
                claims: Vec::new(),
                reasons: vec![InboxChangeReason::Cursor],
                next_change_at,
                cursors: vec![position],
            })
        }))
    }

    fn frame(
        &mut self,
        event: &str,
        data: impl FnOnce(String, u64) -> serde_json::Result<String>,
    ) -> Event {
        self.seq += 1;
        let data = data(epoch().to_string(), self.seq).unwrap_or_else(|error| {
            tracing::error!("inbox stream: a frame could not be encoded: {error}");
            "{}".to_string()
        });
        Event::default().event(event).id(format!("{}:{}", epoch(), self.seq)).data(data)
    }
}

/// The next lifecycle record, or never when the store keeps no feed.
async fn recv_lifecycle(
    receiver: &mut Option<
        tokio::sync::broadcast::Receiver<Arc<crate::session_lifecycle::LifecycleRecord>>,
    >,
) -> Result<Arc<crate::session_lifecycle::LifecycleRecord>, RecvError> {
    recv_broadcast(receiver).await
}

/// The next message of `receiver`, or never once there is none.
async fn recv_broadcast<T: Clone>(
    receiver: &mut Option<tokio::sync::broadcast::Receiver<T>>,
) -> Result<T, RecvError> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "inbox_events_tests.rs"]
mod tests;
