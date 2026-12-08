// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's event stream served from its in-memory topic (HHP-M4,
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! A follower names the last event it holds (`Last-Event-ID`, `?after=`,
//! `?from=`), an opaque [`EventId`]. The stream subscribes to the session's
//! topic before it reads anything, then sends, each once and in order:
//! 1. the events older than the topic's ring after the cursor, from the
//!    session's history in pages of [`HISTORY_PAGE`] events, each read when
//!    the follower has taken the one before (only when the ring does not
//!    cover the cursor; a follow from the start replays the whole session
//!    this way, HHP-M6);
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
//!
//! The session's prevented-halts level (`specs/Prevented-Halts-Metric.md`
//! PHM-AREQ1, § "Publication of the leaves") rides the same stream when the
//! caller asks for it ([`FollowHalts`]): one publication goes out once the
//! follow has caught up, and a fresh one after each live event that changes
//! the level, whether or not `?kinds=` keeps the event. The topic owns the
//! level (it folds every event it publishes, and is seeded with the
//! session's earlier events when it is entered mid-session), so a follower
//! resuming after a cursor is published the whole session's level without
//! reading the history before its cursor. The publications carry no id: they
//! are derived state, never part of the timeline, so `Last-Event-ID` keeps
//! naming the timeline cursor.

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
    ActiveSession, Delivery, EncodedEvent, EventId, EventSeq, HistoryOnlyReason, Numbering,
    Subscription,
};
use crate::state::AppState;
use futures::future::BoxFuture;

/// The events a catch-up reads from history in one read (HHP-M6): a page.
/// A follower's first frame costs one page, however long the gap.
pub(crate) const HISTORY_PAGE: usize = 256;

/// What one history read asks for: the events with `after < id <= through`
/// (no bound for a `None`), the first `limit` of them. `high_water` is the
/// topic's latest seq, which a store-numbered source checks its recording
/// against ([`gap_source_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HistoryRange {
    pub after: Option<EventId>,
    pub through: Option<EventId>,
    pub limit: usize,
    pub high_water: Option<EventSeq>,
}

/// One page of a session's history: events in id order, and whether more
/// of the asked range follow them.
#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryPage {
    pub events: Vec<(EventId, SessionEvent)>,
    pub more: bool,
}

/// The page `range` of `history` (every event with its id, in id order).
pub(crate) fn page_of(history: &[(EventId, SessionEvent)], range: HistoryRange) -> HistoryPage {
    let start = history.partition_point(|(id, _)| range.after.is_some_and(|after| *id <= after));
    let mut page = HistoryPage::default();
    for (id, event) in &history[start..] {
        if range.through.is_some_and(|through| *id > through) {
            break;
        }
        if page.events.len() == range.limit {
            page.more = true;
            break;
        }
        page.events.push((*id, event.clone()));
    }
    page
}

/// Reads a page of a session's history with each event's id, in id order,
/// for a topic numbered as given (production: [`state_history`]); a test
/// passes its own.
/// `None` when the history cannot be numbered like the topic: a
/// store-numbered session whose recording holds uploads the store did not
/// number (their positions in the merged history are not append order).
pub(crate) type HistoryReader = Arc<
    dyn Fn(String, Numbering, HistoryRange) -> BoxFuture<'static, Option<HistoryPage>>
        + Send
        + Sync,
>;

/// A session's whole history with each event's id, in id order, shared.
type NumberedHistory = Arc<Vec<(EventId, SessionEvent)>>;

/// The production [`HistoryReader`] of `state` (one per stream): a
/// store-numbered session's events at their positions (its
/// `session_events.seq`); a producer-numbered session's by
/// [`producer_history`]. A gap's source is chosen at its first page
/// ([`store_gap_source`]):
/// - a store-numbered gap whose recording holds exactly the store's events
///   is read a page at a time on the store's key;
/// - one whose recording holds uploads the store did not number cannot be
///   numbered: `None`, and the topic serves its followers from history;
/// - otherwise (a producer-numbered gap, or a store gap whose recording is
///   not known to match), the whole history is read once and the gap's
///   pages are served from it.
///
/// The next gap (after a lag) chooses again.
fn state_history(state: &AppState) -> HistoryReader {
    let state = state.clone();
    let paging: Arc<tokio::sync::Mutex<Option<GapPaging>>> = Arc::default();
    Arc::new(
        move |session_id: String, numbering: Numbering, range: HistoryRange| {
            let state = state.clone();
            let paging = Arc::clone(&paging);
            Box::pin(async move {
                let mut held = paging.lock().await;
                if held.is_none() {
                    let source = match numbering {
                        Numbering::Store => {
                            store_gap_source(&state, &session_id, range.high_water).await
                        }
                        Numbering::Producer => GapSource::Whole,
                    };
                    *held = Some(match source {
                        GapSource::Ranged => GapPaging::Ranged,
                        GapSource::Unnumbered => return None,
                        GapSource::Whole => GapPaging::Whole(Arc::new(
                            whole_history(&state, &session_id, numbering).await?,
                        )),
                    });
                }
                let ranged = matches!(held.as_ref(), Some(GapPaging::Ranged));
                let page = if ranged {
                    match ranged_page(&state, &session_id, range).await {
                        Some(page) => page,
                        // The key read failed: read the gap whole instead.
                        None => {
                            let whole =
                                Arc::new(whole_history(&state, &session_id, numbering).await?);
                            let page = page_of(&whole, range);
                            *held = Some(GapPaging::Whole(whole));
                            page
                        }
                    }
                } else {
                    match held.as_ref() {
                        Some(GapPaging::Whole(whole)) => page_of(whole, range),
                        _ => HistoryPage::default(),
                    }
                };
                if !page.more {
                    *held = None;
                }
                Some(page)
            })
        },
    )
}

/// How a gap is being paged ([`state_history`]).
enum GapPaging {
    /// A page at a time, from the store's key.
    Ranged,
    /// From the whole history, read once for the gap.
    Whole(NumberedHistory),
}

/// Where a store-numbered gap is read from ([`gap_source_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GapSource {
    /// Its pages, from the store's key.
    Ranged,
    /// Nowhere: the recording holds uploads the store did not number.
    Unnumbered,
    /// The whole history, once.
    Whole,
}

/// What a store-numbered gap's source is decided from ([`gap_source_of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GapEvidence {
    /// The store keeps every event's payload under its seq.
    pub pages: bool,
    /// The topic's latest seq.
    pub high_water: Option<EventSeq>,
    /// The recording's length now, if it is known and exists.
    pub recording_len: Option<u64>,
    /// The recording summary's `(recording_len, agent_event_count)`, if a
    /// row exists.
    pub folded: Option<(u64, u64)>,
}

/// The source of a store-numbered gap (HHP-M6, agreed with hub-perf-ingest).
/// The hub mirrors each store event into the session's recording once, so
/// a current summary counting exactly the topic's high-water seq of agent
/// events means the recording holds the store's events and nothing else,
/// and the store's key serves the gap. More means uploads the store did not
/// number (the merged history cannot be numbered like the topic). Fewer (a
/// mirror write that failed leaves a hole), a summary behind the file, or
/// anything unknown reads the whole history once, as before.
pub(crate) fn gap_source_of(evidence: GapEvidence) -> GapSource {
    let (Some(high_water), Some(len), Some((folded_len, count))) =
        (evidence.high_water, evidence.recording_len, evidence.folded)
    else {
        return GapSource::Whole;
    };
    if !evidence.pages || folded_len != len {
        return GapSource::Whole;
    }
    match count.cmp(&high_water) {
        std::cmp::Ordering::Equal => GapSource::Ranged,
        std::cmp::Ordering::Greater => GapSource::Unnumbered,
        std::cmp::Ordering::Less => GapSource::Whole,
    }
}

/// [`gap_source_of`] for `session_id` now: the store's policy, the topic's
/// high-water seq, the recording's length (one stat, from the recorder
/// table last walked) and its summary row (one indexed read on the read
/// pool). Counted by source (`ah_hub_history_gap_sources_total`).
async fn store_gap_source(
    state: &AppState,
    session_id: &str,
    high_water: Option<EventSeq>,
) -> GapSource {
    let mut evidence = GapEvidence {
        pages: state.session_store.pages_store_events(),
        high_water,
        ..GapEvidence::default()
    };
    if evidence.pages && high_water.is_some() {
        if let Some(path) = super::sessions::last_known_ahr_events_path(state, session_id) {
            evidence.recording_len = tokio::fs::metadata(&path).await.ok().map(|meta| meta.len());
        }
        if evidence.recording_len.is_some() {
            evidence.folded =
                ah_local_db::RecordingSummaries::get(state.db.read_pool(), session_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|row| {
                        Some((
                            u64::try_from(row.recording_len).ok()?,
                            u64::try_from(row.agent_event_count).ok()?,
                        ))
                    });
        }
    }
    let source = gap_source_of(evidence);
    let label = match source {
        GapSource::Ranged => "ranged",
        GapSource::Unnumbered => "unnumbered",
        GapSource::Whole => "unknown",
    };
    ah_hub_metrics::hub().history_gap_sources_total.with(&[label]).inc();
    source
}

/// One page of a store-numbered gap from the store's key; `None` when the
/// read failed.
async fn ranged_page(
    state: &AppState,
    session_id: &str,
    range: HistoryRange,
) -> Option<HistoryPage> {
    let seq = |id: EventId| i64::try_from(id.seq).ok();
    let after = range.after.map_or(Some(0), seq)?;
    let through = match range.through {
        Some(through) => Some(seq(through)?),
        None => None,
    };
    let rows = match state
        .session_store
        .get_session_events_between(session_id, after, through, Some(range.limit + 1))
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                session_id,
                "reading a history gap on the store's key: {error}"
            );
            return None;
        }
    };
    let more = rows.len() > range.limit;
    let events = rows
        .into_iter()
        .take(range.limit)
        .filter_map(|(seq, event)| Some((EventId::from(u64::try_from(seq).ok()?), event)))
        .collect();
    Some(HistoryPage { events, more })
}

/// A session's whole history numbered as its topic numbers it ([`state_history`]).
async fn whole_history(
    state: &AppState,
    session_id: &str,
    numbering: Numbering,
) -> Option<Vec<(EventId, SessionEvent)>> {
    match numbering {
        Numbering::Store => {
            let LoadedSessionEvents {
                events,
                store_event_count,
                ..
            } = load_session_events_with_ahr(state, session_id, "topic_history").await;
            // Uploads the store did not number interleave with its
            // own events by time: positions are no stable ids.
            (events.len() <= store_event_count)
                .then(|| (1..).map(EventId::from).zip(events).collect())
        }
        Numbering::Producer => Some(producer_history(state, session_id, "topic_history").await),
    }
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
                    Numbering::Producer => {
                        producer_history(&state, &session_id, "topic_state_positions").await
                    }
                };
                let LoadedSessionEvents { events: merged, .. } =
                    load_session_events_with_ahr(&state, &session_id, "topic_state_positions")
                        .await;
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
async fn producer_history(
    state: &AppState,
    session_id: &str,
    caller: &'static str,
) -> Vec<(EventId, SessionEvent)> {
    super::sessions::count_history_load("session_events", caller, session_id);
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
    /// A derived publication (the prevented-halts level), its data the
    /// event's public JSON. Sent as a `session` event with no id.
    Derived { data: Bytes },
}

impl Frame {
    /// The SSE event.
    pub fn into_event(self) -> Result<Event, Infallible> {
        Ok(match self {
            Frame::Session { id, data } => Event::default()
                .event(SESSION_SSE_EVENT)
                .id(id.to_string())
                .data(String::from_utf8_lossy(&data)),
            Frame::Derived { data } => {
                Event::default().event(SESSION_SSE_EVENT).data(String::from_utf8_lossy(&data))
            }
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

/// A follower's own fold of the session's prevented-halts level
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1), the one computation
/// [`ah_analytics::SessionPreventedHalts`], kept only while the topic does not
/// know the level and the follower has passed every event from the session's
/// first ([`HaltsSource::Own`]).
///
/// Events read to catch up (history pages, the ring's backlog) are folded
/// quietly, and the level they reach is published once, when the follow has
/// caught up. Each live event is folded as it arrives and a publication
/// follows it whenever the level changed. An event folded twice changes
/// nothing: the fold's dedup keeps each episode, and each refinement, counted
/// once.
struct HaltsFold {
    halts: ah_analytics::SessionPreventedHalts,
    /// A level reached quietly and not yet published. Starts `true`, so the
    /// follow publishes the level once it has caught up even when it is zero.
    pending: bool,
    /// The newest timestamp folded, which stamps a quiet publication.
    timestamp: u64,
}

impl HaltsFold {
    /// A fold for `session_id`, with nothing folded yet.
    fn new(session_id: &str) -> Self {
        Self {
            halts: ah_analytics::SessionPreventedHalts::new(session_id),
            pending: true,
            timestamp: 0,
        }
    }

    /// Fold `event` without publishing; the level is published when the
    /// follow has caught up ([`Self::take_pending`]).
    fn fold_quietly(&mut self, event: &SessionEvent) {
        self.timestamp = self.timestamp.max(event.timestamp());
        if self.halts.fold(event) {
            self.pending = true;
        }
    }

    /// Fold a live `event`; the publication to send after it when the level
    /// changed.
    fn publish_after(&mut self, event: &SessionEvent) -> Option<SessionEvent> {
        self.timestamp = self.timestamp.max(event.timestamp());
        self.halts.publish_after(event)
    }

    /// The publication of a level reached quietly, once.
    fn take_pending(&mut self) -> Option<SessionEvent> {
        std::mem::take(&mut self.pending).then(|| self.halts.publication(self.timestamp))
    }
}

/// Where a follow takes the session's prevented-halts level from.
enum HaltsSource {
    /// The topic, which folds every event it publishes
    /// ([`crate::active_session::TopicPreventedHalts`]): the level its
    /// subscription snapshot carries, then the level each live event carries
    /// when it changed it.
    Topic,
    /// The follower's own fold: the topic does not know the level (it was
    /// entered mid-session and not yet seeded), but this follow has passed
    /// the session from its first event, so what it folded is the whole
    /// session's level.
    Own(Box<HaltsFold>),
    /// Neither yet: a follow resumed after a cursor while the topic does not
    /// know the level. It asks the topic each time it has caught up
    /// ([`ActiveSession::prevented_halts_at`]) and takes the topic's level as
    /// soon as the topic knows it.
    Unknown,
}

/// The session's prevented-halts level a follow publishes
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): once caught up, before the
/// live tail, and after each live event that changes it. The topic owns the
/// level, so the follow reads no history for it, whatever its cursor or
/// `?kinds=`.
///
/// Consistency: the level published once caught up must be the level of the
/// events the follower has been sent. The topic hands it out with the
/// subscription, under the same lock as the ring snapshot and the channel
/// registration ([`Subscription::prevented_halts`]), so it is the level after
/// the last event of the catch-up, and every later event reaches the follow
/// live with the level after it. Taking the topic's level when the follow
/// gets there instead would count events still queued for it. The one other
/// way in, [`ActiveSession::prevented_halts_at`], hands the level out only
/// when the topic's latest event is the follow's last.
pub(crate) struct FollowHalts {
    session_id: String,
    source: HaltsSource,
    /// The topic's level to publish once caught up ([`HaltsSource::Topic`]).
    pending: Option<SessionEvent>,
}

impl FollowHalts {
    /// The level of `session_id`'s follow, nothing known yet.
    pub(crate) fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            source: HaltsSource::Unknown,
            pending: None,
        }
    }

    /// A subscription was taken after `after` (the cursor it was taken with):
    /// take the topic's level when it carries one; otherwise fold from the
    /// session's first event when the follow starts there, or keep the own
    /// fold a follow resuming after a lag has carried up to `after`.
    fn subscribed(&mut self, subscription: &mut Subscription, after: Option<EventId>) {
        if let Some(level) = subscription.prevented_halts.take() {
            self.source = HaltsSource::Topic;
            self.pending = Some(level);
            return;
        }
        self.pending = None;
        if matches!(self.source, HaltsSource::Own(_)) {
            return;
        }
        self.source = if after.is_none() {
            HaltsSource::Own(Box::new(HaltsFold::new(&self.session_id)))
        } else {
            HaltsSource::Unknown
        };
    }

    /// An event the catch-up passed (sent or filtered out).
    fn caught_up_event(&mut self, event: &SessionEvent) {
        if let HaltsSource::Own(fold) = &mut self.source {
            fold.fold_quietly(event);
        }
    }

    /// The follow has caught up to `last` (the last id it passed): the level
    /// to publish now, once.
    fn caught_up(&mut self, topic: &ActiveSession, last: Option<EventId>) -> Option<SessionEvent> {
        match &mut self.source {
            HaltsSource::Topic => self.pending.take(),
            HaltsSource::Own(fold) => fold.take_pending(),
            HaltsSource::Unknown => {
                let level = topic.prevented_halts_at(last)?;
                self.source = HaltsSource::Topic;
                Some(level)
            }
        }
    }

    /// A live `event` the follow passed (sent or filtered out): the level to
    /// publish after it, when it changed.
    fn after_live(&mut self, event: &EncodedEvent) -> Option<SessionEvent> {
        match &mut self.source {
            HaltsSource::Topic => event.prevented_halts_after().cloned(),
            HaltsSource::Own(fold) => fold.publish_after(event.event()),
            HaltsSource::Unknown => {
                // The topic was seeded and this event changed its level: the
                // level after it is the whole session's.
                let level = event.prevented_halts_after().cloned()?;
                self.source = HaltsSource::Topic;
                Some(level)
            }
        }
    }
}

/// Record an event the catch-up passed in `halts`, when the follow publishes
/// the level.
fn fold_quietly(halts: &mut Option<FollowHalts>, event: &SessionEvent) {
    if let Some(halts) = halts {
        halts.caught_up_event(event);
    }
}

/// The frame of a derived publication.
fn derived_frame(event: &SessionEvent, policy: RedactionPolicy) -> Frame {
    Frame::Derived {
        data: encode(event, policy),
    }
}

/// A subscription and the frames to send before its live events: the first
/// page of the history gap, and the rest of the gap to page through before
/// the ring's backlog, or the backlog itself when there is no gap.
struct CaughtUp {
    subscription: Subscription,
    frames: VecDeque<Frame>,
    paging: Option<Paging>,
}

/// A history gap being paged through ([`next_page`]): the last id read, the
/// gap's end, and the ring's backlog, sent after the gap's last page.
struct Paging {
    after: Option<EventId>,
    through: Option<EventId>,
    backlog: Vec<Arc<EncodedEvent>>,
}

/// Subscribe to `topic` after `after` and read the first page of what the
/// ring does not cover. `None` when the topic serves its followers from
/// history only.
async fn catch_up(
    history: &HistoryReader,
    topic: &ActiveSession,
    after: Option<EventId>,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
    halts: &mut Option<FollowHalts>,
) -> Option<CaughtUp> {
    let mut subscription = topic.subscribe(after);
    if subscription.history_only.is_some() {
        return None;
    }
    let mut subscribed_after = after;
    if subscription.cursor_ahead {
        // An id the topic never published (another hub's, or a stale one):
        // replay the session from its start rather than skip what the
        // follower may lack.
        subscription = topic.subscribe(None);
        subscribed_after = None;
    }
    if let Some(halts) = halts.as_mut() {
        halts.subscribed(&mut subscription, subscribed_after);
    }
    let after = subscription.history.map_or(after, |gap| gap.after);
    let backlog = std::mem::take(&mut subscription.backlog);
    let mut frames = VecDeque::new();
    let mut paging = None;
    match subscription.history {
        // The history read gives each event the id the topic gives it, so the
        // handover to the ring has no gap and no duplicate.
        Some(gap) => {
            paging = Some(Paging {
                after,
                through: gap.through,
                backlog,
            });
            let read = next_page(
                history,
                topic,
                cursor,
                policy,
                &mut subscription,
                &mut paging,
                &mut frames,
                halts,
            )
            .await;
            if !read {
                return None;
            }
        }
        None => push_backlog(&mut frames, backlog, cursor, policy, halts),
    }
    Some(CaughtUp {
        subscription,
        frames,
        paging,
    })
}

fn push_backlog(
    frames: &mut VecDeque<Frame>,
    backlog: Vec<Arc<EncodedEvent>>,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
    halts: &mut Option<FollowHalts>,
) {
    for event in backlog {
        fold_quietly(halts, event.event());
        if cursor.keeps(event.event()) {
            frames.push_back(published_frame(&event, policy));
        }
    }
}

/// Read the next page of `paging`'s gap into `frames`, each event marked
/// delivered as it is passed (so a lag resumes after it). After the gap's
/// last page come the ring's backlog and the end of paging. `false` when the
/// history can no longer be numbered like the topic (which then serves its
/// followers from history only).
// One parameter past clippy's limit: the follow's state is threaded through
// by reference from both its owners (`catch_up` and `Follow::next`), which
// hold it in different shapes.
#[allow(clippy::too_many_arguments)]
async fn next_page(
    history: &HistoryReader,
    topic: &ActiveSession,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
    subscription: &mut Subscription,
    paging: &mut Option<Paging>,
    frames: &mut VecDeque<Frame>,
    halts: &mut Option<FollowHalts>,
) -> bool {
    let Some(gap) = paging.as_mut() else {
        return true;
    };
    let numbering = topic.numbering().unwrap_or(Numbering::Store);
    let range = HistoryRange {
        after: gap.after,
        through: gap.through,
        limit: HISTORY_PAGE,
        high_water: topic.last_seq(),
    };
    let Some(page) = history(topic.id().to_string(), numbering, range).await else {
        topic.serve_from_history(HistoryOnlyReason::SourceChanged);
        return false;
    };
    let last_page = !page.more || page.events.is_empty();
    for (id, event) in page.events {
        if gap.after.is_some_and(|after| id <= after)
            || gap.through.is_some_and(|through| id > through)
        {
            continue;
        }
        gap.after = Some(id);
        subscription.mark_delivered(id);
        fold_quietly(halts, &event);
        if cursor.keeps(&event) {
            frames.push_back(frame(id, encode(&event, policy)));
        }
    }
    if last_page {
        if let Some(gap) = paging.take() {
            if let Some(through) = gap.through {
                subscription.mark_delivered(through);
            }
            push_backlog(frames, gap.backlog, cursor, policy, halts);
        }
    }
    true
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
    /// The history gap still to page through, before the live events.
    paging: Option<Paging>,
    /// The prevented-halts level the follow publishes, when it does.
    halts: Option<FollowHalts>,
}

impl Follow {
    /// The next frame, or `None` when the stream ends (the topic is gone, or
    /// a lag could not be resumed from the topic).
    async fn next(&mut self) -> Option<Frame> {
        loop {
            if let Some(frame) = self.frames.pop_front() {
                return Some(frame);
            }
            if self.paging.is_some() {
                let subscription = self.subscription.as_mut()?;
                let read = next_page(
                    &self.history,
                    &self.topic,
                    &self.cursor,
                    self.policy,
                    subscription,
                    &mut self.paging,
                    &mut self.frames,
                    &mut self.halts,
                )
                .await;
                if !read {
                    // Not servable from the topic any more, mid-gap: end as
                    // an unresumable lag does, after the last id passed.
                    let after = subscription.last_id();
                    self.paging = None;
                    self.frames.push_back(lagged_frame(after));
                    self.end_after_lag(after).await;
                }
                continue;
            }
            // Caught up: publish the level of what the catch-up passed,
            // before the next live event.
            let last = self.subscription.as_ref()?.last_id();
            if let Some(publication) =
                self.halts.as_mut().and_then(|halts| halts.caught_up(&self.topic, last))
            {
                return Some(derived_frame(&publication, self.policy));
            }
            match self.subscription.as_mut()?.recv().await? {
                Delivery::Event(event) => {
                    // Whether or not `?kinds=` keeps the event: a follower
                    // that filters the source events out still needs the
                    // level.
                    if let Some(publication) =
                        self.halts.as_mut().and_then(|halts| halts.after_live(&event))
                    {
                        self.frames.push_back(derived_frame(&publication, self.policy));
                    }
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
                        &mut self.halts,
                    ))
                    .await;
                    match resumed {
                        Some(CaughtUp {
                            subscription,
                            frames,
                            paging,
                        }) => {
                            self.subscription = Some(subscription);
                            self.frames.extend(frames);
                            self.paging = paging;
                        }
                        None => self.end_after_lag(after).await,
                    }
                }
            }
        }
    }

    /// Not servable from the topic any more: end after the `lagged` frame
    /// last queued, which names the legacy stream's position of the last
    /// event passed (`after`) as its SSE id, so the reconnect resumes there
    /// with no gap and no repeat.
    async fn end_after_lag(&mut self, after: Option<EventId>) {
        self.subscription = None;
        if let (Some(after), Some(numbering)) = (after, self.topic.numbering()) {
            let legacy = (self.positions)(self.topic.id().to_string(), numbering, after).await;
            if let Some(Frame::Lagged { legacy: slot, .. }) = self.frames.back_mut() {
                *slot = legacy;
            }
        }
    }
}

/// The session's timeline served from its topic: catch-up then live, every
/// frame with its id, a `lagged` frame and a resume when the follower falls
/// behind. `None` when the topic cannot serve this follower (it serves its
/// followers from history only, or its history cannot be numbered like the
/// topic); the caller then serves the legacy stream.
///
/// The catch-up may read the session's whole history (a producer-numbered
/// topic has no ranged read), so the caller awaits this inside the response
/// stream, never before it answers (M2f: a recorder's stream stalled behind
/// that read).
///
/// The stream also publishes the session's prevented-halts level, which it
/// takes from the topic ([`FollowHalts`]): it reads no history for it.
pub(crate) async fn follow_session_topic(
    state: &AppState,
    topic: Arc<ActiveSession>,
    cursor: StreamCursor,
    policy: RedactionPolicy,
) -> Option<SessionSseStream> {
    let frames = follow_topic_publishing(
        topic,
        state_history(state),
        state_positions(state),
        cursor,
        policy,
        true,
    )
    .await?;
    Some(Box::pin(frames.map(Frame::into_event)))
}

/// The `cache_warmth` frames of `topic` (HHP-M4 F7: from the topic, not from
/// the tracker's channel every stream would otherwise filter).
pub(crate) fn topic_warmth(topic: &ActiveSession) -> SessionSseStream {
    warmth_stream(topic)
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
// The follow without the prevented-halts level, which only the tests take:
// production follows go through `follow_session_topic`.
#[cfg(test)]
pub(crate) async fn follow_topic(
    topic: Arc<ActiveSession>,
    history: HistoryReader,
    positions: PositionReader,
    cursor: StreamCursor,
    policy: RedactionPolicy,
) -> Option<futures::stream::BoxStream<'static, Frame>> {
    follow_topic_publishing(topic, history, positions, cursor, policy, false).await
}

/// [`topic_event_stream`]'s frames over `topic`, reading history with
/// `history`, and the prevented-halts level's publications when
/// `publish_halts` is set ([`FollowHalts`]).
pub(crate) async fn follow_topic_publishing(
    topic: Arc<ActiveSession>,
    history: HistoryReader,
    positions: PositionReader,
    cursor: StreamCursor,
    policy: RedactionPolicy,
    publish_halts: bool,
) -> Option<futures::stream::BoxStream<'static, Frame>> {
    let session_id = topic.id().to_string();
    let mut halts = publish_halts.then(|| FollowHalts::new(session_id.clone()));
    let CaughtUp {
        subscription,
        frames,
        paging,
    } = Box::pin(catch_up(
        &history,
        &topic,
        cursor.after,
        &cursor,
        policy,
        &mut halts,
    ))
    .await?;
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
        paging,
        halts,
    };
    Some(Box::pin(stream::unfold(follow, |mut follow| async move {
        let frame = follow.next().await?;
        Some((frame, follow))
    })))
}

#[cfg(test)]
#[path = "topic_event_stream_tests.rs"]
mod tests;
