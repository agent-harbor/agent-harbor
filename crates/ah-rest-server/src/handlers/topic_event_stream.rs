// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's event stream served from its in-memory topic (HHP-M4,
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! A follower names the last event it holds (`Last-Event-ID`, `?after=`,
//! `?from=`), an opaque [`EventId`]. The stream subscribes to the session's
//! topic before it reads anything, then sends, each once and in order:
//! 1. the events older than the topic's ring after the cursor, from one read
//!    of the session's history (only when the ring does not cover the cursor);
//! 2. the ring's events after the cursor;
//! 3. live events as they are published.
//!
//! Every event frame carries its id, so a reconnect resumes exactly. A
//! follower that falls behind the topic's channel is sent a `lagged` event
//! (`{"after": "<id>"}`, the last id the stream passed in the session's
//! order) and the stream resumes after it: from the ring, or from history.
//!
//! `?kinds=` keeps only the events of the named wire types (a comma list,
//! e.g. `llm_usage`). It is applied before encoding; ids stay those of the
//! session's one order, so a filtered stream's `Last-Event-ID` resumes
//! strictly after it and neither replays an event the filter passed over nor
//! loses one it keeps.
//!
//! A follower enters the session's topic if it has none yet
//! (`SessionStore::follower_topic`), so the history it reads and the live
//! events it gets are numbered alike: a store-numbered session by position
//! (its `session_events.seq`), a producer-numbered (direct) session by
//! [`producer_history`]. Only a history-only topic, or a store that keeps
//! no topics, is left to the caller's legacy stream, which reads the whole
//! history once.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use axum::response::sse::Event;
use futures::StreamExt as _;
use futures::stream;

use ah_rest_api_contract::SessionEvent;
use ah_rest_api_contract::redaction::RedactionPolicy;

use crate::active_session::{
    ActiveSession, Delivery, EncodedEvent, EventId, HistoryOnlyReason, Numbering, Subscription,
};
use crate::state::AppState;
use futures::future::BoxFuture;

/// Reads a session's whole history with each event's id, in id order, for a
/// topic numbered as given (production: [`state_history`]); a test passes its
/// own.
/// `None` when the history cannot be numbered like the topic: a
/// store-numbered session whose recording holds uploads the store did not
/// number (their positions in the merged history are not append order).
pub(crate) type HistoryReader = Arc<
    dyn Fn(String, Numbering) -> BoxFuture<'static, Option<Vec<(EventId, SessionEvent)>>>
        + Send
        + Sync,
>;

/// The production [`HistoryReader`] of `state`: a store-numbered session's
/// events at their positions (its `session_events.seq`); a producer-numbered
/// session's by [`producer_history`].
fn state_history(state: &AppState) -> HistoryReader {
    let state = state.clone();
    Arc::new(move |session_id: String, numbering: Numbering| {
        let state = state.clone();
        Box::pin(async move {
            match numbering {
                Numbering::Store => {
                    let LoadedSessionEvents {
                        events,
                        store_event_count,
                        ..
                    } = load_session_events_with_ahr(&state, &session_id).await;
                    // Uploads the store did not number interleave with its
                    // own events by time: positions are no stable ids.
                    (events.len() <= store_event_count)
                        .then(|| (1..).map(EventId::from).zip(events).collect())
                }
                Numbering::Producer => Some(producer_history(&state, &session_id).await),
            }
        })
    })
}

/// Where the legacy stream serves a topic's event: `(session, numbering,
/// id)` to the legacy position (1-based, in the merged history) of the event
/// at `id`, `None` when it cannot be placed.
pub(crate) type PositionReader =
    Arc<dyn Fn(String, Numbering, EventId) -> BoxFuture<'static, Option<EventId>> + Send + Sync>;

/// The production [`PositionReader`] of `state`: the topic-numbered history
/// (the store's events at their seq, or [`producer_history`]) walked against
/// the merged history the legacy stream numbers by position.
fn state_positions(state: &AppState) -> PositionReader {
    let state = state.clone();
    Arc::new(
        move |session_id: String, numbering: Numbering, id: EventId| {
            let state = state.clone();
            Box::pin(async move {
                let numbered: Vec<(EventId, SessionEvent)> = match numbering {
                    Numbering::Store => {
                        let events =
                            state.session_store.get_session_events(&session_id).await.ok()?;
                        (1..).map(EventId::from).zip(events).collect()
                    }
                    Numbering::Producer => producer_history(&state, &session_id).await,
                };
                let LoadedSessionEvents { events: merged, .. } =
                    load_session_events_with_ahr(&state, &session_id).await;
                legacy_position(&numbered, &merged, id)
            })
        },
    )
}

/// The 1-based position in `merged` (the legacy stream's numbering) of the
/// last event of `numbered` at or before `id`: `merged` holds `numbered`'s
/// events in their order, interleaved with others, so walking both in step
/// finds it. `None` when no such event is found in order.
pub(crate) fn legacy_position(
    numbered: &[(EventId, SessionEvent)],
    merged: &[SessionEvent],
    id: EventId,
) -> Option<EventId> {
    let target = numbered.iter().rposition(|(numbered_id, _)| *numbered_id <= id)?;
    let mut next = 0;
    for (index, event) in merged.iter().enumerate() {
        if numbered.get(next).is_some_and(|(_, wanted)| wanted == event) {
            if next == target {
                return Some(EventId::from(index as u64 + 1));
            }
            next += 1;
        }
    }
    None
}

/// A producer-numbered (direct) session's history with the ids its topic
/// gives its events: an uploaded event its record's `event_idx`, the hub's
/// own event `p.k` from its stored row (`k` its `session_events.seq`, `p` the
/// anchor stored with it). One read of the recording and of the rows.
async fn producer_history(state: &AppState, session_id: &str) -> Vec<(EventId, SessionEvent)> {
    super::sessions::count_history_load("session_events", session_id);
    let rows = match ah_local_db::SessionEventStore::new(state.db.pool())
        .read_after(session_id, 0)
        .await
    {
        Ok(rows) => rows
            .into_iter()
            .filter_map(|row| Some((u64::try_from(row.seq).ok()?, row.payload?)))
            .collect(),
        Err(error) => {
            tracing::warn!(
                session_id,
                "reading a direct session's stored events: {error}"
            );
            Vec::new()
        }
    };
    let recorded = match super::sessions::session_ahr_events_path(state, session_id).await {
        Some(path) => tokio::task::spawn_blocking(move || {
            let mut recorded = Vec::new();
            let _ = crate::ahr_events::visit_indexed_session_events(&path, |idx, event| {
                recorded.push((idx, event))
            });
            recorded
        })
        .await
        .unwrap_or_default(),
        None => Vec::new(),
    };
    assemble_producer_history(rows, recorded)
}

/// [`producer_history`]'s ids from the stored rows (`seq`, payload) and the
/// recording's events (`event_idx`, event). The hub mirrors its own events
/// into the recording too, numbered by its own count; a recorded event equal
/// to a stored one is that mirror and is dropped (as the merged history drops
/// it). A stored event without an anchor (stored before topics numbered by
/// producers) sorts as anchored at 0. Sorted by id; of events sharing an id
/// the first is kept.
pub(crate) fn assemble_producer_history(
    rows: Vec<(u64, String)>,
    recorded: Vec<(u32, SessionEvent)>,
) -> Vec<(EventId, SessionEvent)> {
    let mut mirrored: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    let mut history = Vec::with_capacity(rows.len() + recorded.len());
    for (seq, payload) in rows {
        let Ok(event) = serde_json::from_str::<SessionEvent>(&payload) else {
            continue;
        };
        let anchor = crate::models::stream_anchor_of(&payload).unwrap_or(0);
        *mirrored.entry(serde_json::to_vec(&event).unwrap_or_default()).or_default() += 1;
        history.push((
            EventId::new(anchor, u32::try_from(seq).unwrap_or(u32::MAX)),
            event,
        ));
    }
    for (event_idx, event) in recorded {
        if let Some(count) = mirrored.get_mut(&serde_json::to_vec(&event).unwrap_or_default()) {
            if *count > 0 {
                *count -= 1;
                continue;
            }
        }
        history.push((EventId::from(u64::from(event_idx)), event));
    }
    history.sort_by_key(|(id, _)| *id);
    history.dedup_by_key(|(id, _)| *id);
    history
}

use super::sessions::{
    LoadedSessionEvents, SessionSseStream, load_session_events_with_ahr,
    public_session_event_json_scoped,
};

/// The SSE event type of a session event frame.
pub(crate) const SESSION_SSE_EVENT: &str = "session";
/// The SSE event type that tells a follower it fell behind
/// (`{"after": "<id>"}`).
pub(crate) const LAGGED_SSE_EVENT: &str = "lagged";

/// Where a follower resumes and what it keeps: the parsed `Last-Event-ID` /
/// `?after=` / `?from=` and `?kinds=` of an event-stream request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StreamCursor {
    /// The last event the follower holds; `None`: from the first.
    pub after: Option<EventId>,
    /// The event types the follower keeps; `None`: all.
    pub kinds: Option<Arc<EventKinds>>,
}

impl StreamCursor {
    /// Whether `event` passes the follower's `?kinds=` filter.
    pub fn keeps(&self, event: &SessionEvent) -> bool {
        self.kinds.as_ref().is_none_or(|kinds| kinds.keeps(event))
    }

    /// Whether the remote proxy's usage records (`llm_usage`) pass the filter.
    pub fn keeps_usage(&self) -> bool {
        self.kinds.as_ref().is_none_or(|kinds| kinds.0.contains("llm_usage"))
    }
}

/// A `?kinds=` filter: a set of `SessionEvent` wire type names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventKinds(HashSet<&'static str>);

impl EventKinds {
    /// Parse a comma list of wire type names. Every name must be one of
    /// [`session_event_kinds`]; the error names the unknown ones and lists
    /// the valid ones.
    pub fn parse(list: &str) -> Result<Self, String> {
        let valid = session_event_kinds();
        let mut kinds = HashSet::new();
        let mut unknown = Vec::new();
        for name in list.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            match valid.iter().find(|valid| **valid == name) {
                Some(valid) => {
                    kinds.insert(*valid);
                }
                None => unknown.push(name.to_string()),
            }
        }
        if !unknown.is_empty() {
            return Err(format!(
                "unknown event kind(s) {} in kinds=; the valid kinds are: {}",
                unknown.join(", "),
                valid.join(", ")
            ));
        }
        if kinds.is_empty() {
            return Err(format!(
                "kinds= names no event kind; the valid kinds are: {}",
                valid.join(", ")
            ));
        }
        Ok(Self(kinds))
    }

    fn keeps(&self, event: &SessionEvent) -> bool {
        self.0.contains(crate::gateway_event_ingest::session_event_kind(event))
    }
}

/// Every `SessionEvent` wire type name, as serde writes the `type` tag,
/// learned once from serde itself (its "unknown variant … expected one of …"
/// error lists them), so the list cannot drift from the enum.
pub(crate) fn session_event_kinds() -> &'static [&'static str] {
    static KINDS: OnceLock<Vec<&'static str>> = OnceLock::new();
    KINDS.get_or_init(|| {
        let error = serde_json::from_str::<SessionEvent>(r#"{"type":"\u0000"}"#)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        let listed = error.split("expected one of").nth(1).unwrap_or_default();
        listed
            .split('`')
            .skip(1)
            .step_by(2)
            .map(|name| &*Box::leak(name.to_string().into_boxed_str()))
            .collect()
    })
}

/// Parse an event-stream request's cursor: `?from=`, then `?after=`, then the
/// `Last-Event-ID` header (an explicit query wins, even malformed, so a
/// caller never resumes from an unexpected place; a malformed id resumes
/// from the first event), and `?kinds=`. An unknown kind is the error, for a
/// 400.
pub(crate) fn parse_stream_cursor(
    from: Option<&str>,
    after: Option<&str>,
    last_event_id: Option<&str>,
    kinds: Option<&str>,
) -> Result<StreamCursor, String> {
    let cursor = match from.or(after) {
        Some(value) => value.trim().parse::<EventId>().ok(),
        None => last_event_id.and_then(|value| value.trim().parse::<EventId>().ok()),
    };
    // Cursor 0 is "before the first event", as positional cursors had it.
    let after = cursor.filter(|id| *id > EventId::default());
    let kinds = kinds.map(EventKinds::parse).transpose()?.map(Arc::new);
    Ok(StreamCursor { after, kinds })
}

/// What the stream sends, before it is an SSE [`Event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// A session event at its id, its data the event's public JSON.
    Session { id: EventId, data: Bytes },
    /// The follower fell behind; the stream resumes after `after`.
    /// `legacy`: set on the frame that ends a topic follow (the topic turned
    /// history-only); the legacy stream's position of the `after` event, sent
    /// as the frame's SSE id, so the reconnect resumes there exactly.
    Lagged {
        after: Option<EventId>,
        legacy: Option<EventId>,
    },
}

impl Frame {
    /// The SSE event.
    pub fn into_event(self) -> Result<Event, Infallible> {
        Ok(match self {
            Frame::Session { id, data } => Event::default()
                .event(SESSION_SSE_EVENT)
                .id(id.to_string())
                .data(String::from_utf8_lossy(&data)),
            Frame::Lagged { after, legacy } => {
                let after = legacy.or(after);
                let data = serde_json::json!({ "after": after.map(|id| id.to_string()) });
                let event = Event::default().event(LAGGED_SSE_EVENT).data(data.to_string());
                match legacy {
                    Some(id) => event.id(id.to_string()),
                    None => event,
                }
            }
        })
    }
}

/// The frame of an event at `id`.
fn frame(id: EventId, data: Bytes) -> Frame {
    Frame::Session { id, data }
}

/// The public JSON of `event` for `policy`, as SSE frame data.
fn encode(event: &SessionEvent, policy: RedactionPolicy) -> Bytes {
    Bytes::from(public_session_event_json_scoped(event, policy).to_string())
}

/// The frame of a published event: its data encoded once per policy and
/// shared by every follower ([`EncodedEvent::frame`]).
fn published_frame(event: &EncodedEvent, policy: RedactionPolicy) -> Frame {
    frame(event.id(), event.frame(policy, encode))
}

fn lagged_frame(after: Option<EventId>) -> Frame {
    Frame::Lagged {
        after,
        legacy: None,
    }
}

/// A subscription and the frames to send before its live events: the
/// history gap (read once) and the ring's backlog, all after `after`.
struct CaughtUp {
    subscription: Subscription,
    frames: VecDeque<Frame>,
}

/// Subscribe to `topic` after `after` and read what the ring does not
/// cover. `None` when the topic serves its followers from history only.
async fn catch_up(
    history: &HistoryReader,
    topic: &ActiveSession,
    after: Option<EventId>,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
) -> Option<CaughtUp> {
    let mut subscription = topic.subscribe(after);
    if subscription.history_only.is_some() {
        return None;
    }
    if subscription.cursor_ahead {
        // An id the topic never published (another hub's, or a stale one):
        // replay the session from its start rather than skip what the
        // follower may lack.
        subscription = topic.subscribe(None);
    }
    let after = subscription.history.map_or(after, |gap| gap.after);
    let mut frames = VecDeque::new();
    if let Some(gap) = subscription.history {
        // The history read gives each event the id the topic gives it, so the
        // handover to the ring has no gap and no duplicate.
        let numbering = topic.numbering().unwrap_or(Numbering::Store);
        let Some(events) = history(topic.id().to_string(), numbering).await else {
            topic.serve_from_history(HistoryOnlyReason::SourceChanged);
            return None;
        };
        let mut last = None;
        for (id, event) in events {
            if after.is_some_and(|after| id <= after) {
                continue;
            }
            if gap.through.is_some_and(|through| id > through) {
                break;
            }
            last = Some(id);
            if cursor.keeps(&event) {
                frames.push_back(frame(id, encode(&event, policy)));
            }
        }
        if let Some(read) = gap.through.or(last) {
            subscription.mark_delivered(read);
        }
    }
    for event in std::mem::take(&mut subscription.backlog) {
        if cursor.keeps(event.event()) {
            frames.push_back(published_frame(&event, policy));
        }
    }
    Some(CaughtUp {
        subscription,
        frames,
    })
}

/// A follow in progress: the frames due before the next live event, and the
/// subscription (`None` once the stream is to end after those frames).
struct Follow {
    history: HistoryReader,
    positions: PositionReader,
    topic: Arc<ActiveSession>,
    cursor: StreamCursor,
    policy: RedactionPolicy,
    subscription: Option<Subscription>,
    frames: VecDeque<Frame>,
}

impl Follow {
    /// The next frame, or `None` when the stream ends (the topic is gone, or
    /// a lag could not be resumed from the topic).
    async fn next(&mut self) -> Option<Frame> {
        loop {
            if let Some(frame) = self.frames.pop_front() {
                return Some(frame);
            }
            match self.subscription.as_mut()?.recv().await? {
                Delivery::Event(event) => {
                    if self.cursor.keeps(event.event()) {
                        return Some(published_frame(&event, self.policy));
                    }
                }
                Delivery::Lagged { after } => {
                    // Tell the follower, then resume after the last id the
                    // stream passed (sent or filtered), in the session's order.
                    self.frames.push_back(lagged_frame(after));
                    let resumed = Box::pin(catch_up(
                        &self.history,
                        &self.topic,
                        after,
                        &self.cursor,
                        self.policy,
                    ))
                    .await;
                    match resumed {
                        Some(CaughtUp {
                            subscription,
                            frames,
                        }) => {
                            self.subscription = Some(subscription);
                            self.frames.extend(frames);
                        }
                        // Not servable from the topic any more: end after the
                        // `lagged` frame, which names the legacy stream's
                        // position of the last event passed as its SSE id, so
                        // the reconnect resumes there with no gap and no repeat.
                        None => {
                            self.subscription = None;
                            if let (Some(after), Some(numbering)) = (after, self.topic.numbering())
                            {
                                let legacy =
                                    (self.positions)(self.topic.id().to_string(), numbering, after)
                                        .await;
                                if let Some(Frame::Lagged { legacy: slot, .. }) =
                                    self.frames.back_mut()
                                {
                                    *slot = legacy;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The streams a follower of a topic merges: its timeline, and its
/// session's cache-warmth changes (HHP-M4 F7: from the topic, not from the
/// tracker's channel every stream would otherwise filter).
pub(crate) struct TopicStreams {
    pub timeline: SessionSseStream,
    pub warmth: SessionSseStream,
}

/// The session's event stream served from its topic: catch-up then live,
/// every frame with its id, a `lagged` frame and a resume when the follower
/// falls behind. `None` when the session has no topic this module can serve
/// from; the caller then uses its legacy stream.
pub(crate) async fn topic_event_stream(
    state: &AppState,
    session_id: &str,
    cursor: StreamCursor,
    policy: RedactionPolicy,
) -> Option<TopicStreams> {
    let topic = state.session_store.follower_topic(session_id).await?;
    let warmth = warmth_stream(&topic);
    let frames = follow_topic(
        topic,
        state_history(state),
        state_positions(state),
        cursor,
        policy,
    )
    .await?;
    Some(TopicStreams {
        timeline: Box::pin(frames.map(Frame::into_event)),
        warmth,
    })
}

/// The `cache_warmth` frames of `topic`: every later change of its
/// session's estimate. Frames carry no id (the estimate is derived state and
/// is never replayed), so `Last-Event-ID` keeps naming the timeline cursor.
fn warmth_stream(topic: &ActiveSession) -> SessionSseStream {
    let changes = topic.watch_warmth();
    Box::pin(stream::unfold(changes, |mut changes| async move {
        loop {
            changes.changed().await.ok()?;
            let update = changes.borrow_and_update().clone();
            let Some(update) = update else { continue };
            match serde_json::to_string(&*update) {
                Ok(payload) => {
                    let frame = Event::default()
                        .event(ah_rest_api_contract::CACHE_WARMTH_SSE_EVENT)
                        .data(payload);
                    return Some((Ok(frame), changes));
                }
                Err(error) => tracing::warn!(%error, "SSE: could not encode a cache_warmth update"),
            }
        }
    }))
}

/// [`topic_event_stream`]'s frames over `topic`, reading history with
/// `history`.
pub(crate) async fn follow_topic(
    topic: Arc<ActiveSession>,
    history: HistoryReader,
    positions: PositionReader,
    cursor: StreamCursor,
    policy: RedactionPolicy,
) -> Option<futures::stream::BoxStream<'static, Frame>> {
    let session_id = topic.id().to_string();
    let CaughtUp {
        subscription,
        frames,
    } = Box::pin(catch_up(&history, &topic, cursor.after, &cursor, policy)).await?;
    tracing::debug!(
        session_id = %session_id,
        after = ?cursor.after,
        catch_up = frames.len(),
        "SSE: following the session's topic"
    );
    let follow = Follow {
        history,
        positions,
        topic,
        cursor,
        policy,
        subscription: Some(subscription),
        frames,
    };
    Some(Box::pin(stream::unfold(follow, |mut follow| async move {
        let frame = follow.next().await?;
        Some((frame, follow))
    })))
}

#[cfg(test)]
#[path = "topic_event_stream_tests.rs"]
mod tests;
