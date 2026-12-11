// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Manager conversation's fused event stream (`specs/Manager-Agent.md`
//! § Manager Conversations, "A conversation is a session";
//! `specs/REST-Service/API.md` § `GET /manager/conversations/{id}/events`).
//!
//! A conversation is served by several sessions in turn: its own session
//! during a back-and-forth, a fresh fork after it went quiet. Each routing
//! decision is recorded on the conversation as a [`ConversationLineage`]. The
//! stream shows all of it as one conversation, in three frame types:
//!
//! - `turn`: a turn of the conversation;
//! - `lineage`: one routing decision, in the order the decisions were made,
//!   and always before the first event of the session it names;
//! - `session`: an event of a serving session, except the prompts the server
//!   gave it (its seed, its kick-off, its follow-ups: `user_input` events),
//!   which the operator's own turns stand for.
//!
//! **Resuming.** A frame's id is the stream's [`Cursor`] after that frame: how
//! many turns and decisions were delivered, and the store sequence number of
//! the last event delivered of each serving session. A reconnect with that id
//! gets every frame not yet delivered, and none twice. The cursor names
//! sessions by their position in the decision list, which only grows, so it
//! stays valid as the conversation goes on.
//!
//! **Order.** Each read of the conversation ([`fuse`]) merges what is new by
//! time, with the two rules above, so a replay and a live follow give the
//! same order for what was recorded before the read.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use ah_rest_api_contract::SessionEvent;
use ah_rest_api_contract::areq_ledger::{ConversationLineage, ConversationTurn};
use axum::response::sse::Event;

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The cursor's version tag, the first field of every frame id.
const CURSOR_TAG: &str = "c1";
/// The most events read from one serving session per read; the rest are read
/// at once by the next one.
const EVENTS_PER_READ: usize = 2_000;
/// How long a follower waits for a change before reading again anyway: the
/// session store signals no new event of a serving session.
const POLL: Duration = Duration::from_millis(500);

/// Where a reader of the stream is ([module docs](self), "Resuming").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    /// Turns delivered: every turn up to this `seq`.
    pub turns: u64,
    /// Routing decisions delivered: the first `lineage` of the list.
    pub lineage: usize,
    /// Per serving session, in the order the decisions first name them, the
    /// store sequence number of its last event delivered (0: none).
    pub events: Vec<i64>,
}

impl Cursor {
    /// The frame id this cursor is: `c1.<turns>.<lineage>[.<seq>…]`.
    pub fn encode(&self) -> String {
        let mut id = format!("{CURSOR_TAG}.{}.{}", self.turns, self.lineage);
        for seq in &self.events {
            id.push('.');
            id.push_str(&seq.to_string());
        }
        id
    }

    /// The cursor a frame id names. Anything else is an error a client must
    /// hear about, not a silent replay from the start.
    pub fn parse(id: &str) -> Result<Self, String> {
        let bad = || format!("`{id}` is not a conversation stream id");
        let mut fields = id.trim().split('.');
        if fields.next() != Some(CURSOR_TAG) {
            return Err(bad());
        }
        let turns = fields.next().and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let lineage = fields.next().and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let events = fields
            .map(|f| f.parse::<i64>().ok().filter(|seq| *seq >= 0))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)?;
        Ok(Self {
            turns,
            lineage,
            events,
        })
    }

    /// The stream's position from the request: the `from` query, else the
    /// `Last-Event-ID` header, else the start.
    pub fn from_request(from: Option<&str>, last_event_id: Option<&str>) -> Result<Self, String> {
        match from.or(last_event_id) {
            Some(id) if !id.trim().is_empty() => Self::parse(id),
            _ => Ok(Self::default()),
        }
    }
}

/// One frame of the stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Turn(ConversationTurn),
    Lineage(ConversationLineage),
    Session {
        session_id: String,
        event: Box<SessionEvent>,
    },
}

impl Frame {
    /// The SSE event name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Turn(_) => "turn",
            Self::Lineage(_) => "lineage",
            Self::Session { .. } => "session",
        }
    }

    /// The SSE data.
    pub fn data(&self) -> serde_json::Result<String> {
        match self {
            Self::Turn(turn) => serde_json::to_string(turn),
            Self::Lineage(lineage) => serde_json::to_string(lineage),
            Self::Session { session_id, event } => serde_json::to_string(&serde_json::json!({
                "sessionId": session_id,
                "event": event,
            })),
        }
    }
}

/// The serving sessions, in the order the decisions first name them: the
/// order of [`Cursor::events`].
pub fn serving_sessions(lineage: &[ConversationLineage]) -> Vec<String> {
    let mut sessions: Vec<String> = Vec::new();
    for entry in lineage {
        if !sessions.contains(&entry.session_id) {
            sessions.push(entry.session_id.clone());
        }
    }
    sessions
}

/// Whether the stream leaves `event` out: a prompt the server gave a serving
/// session. The operator's turns stand for what the operator wrote.
fn left_out(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::UserInput(_))
}

fn millis(at: chrono::DateTime<chrono::Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).unwrap_or(0)
}

/// The frames that follow `cursor`, given the conversation's `turns` and
/// `lineage` and, per serving session ([`serving_sessions`] order), its events
/// after the cursor with their store sequence numbers. Each frame comes with
/// its id; `cursor` ends past everything given.
pub fn fuse(
    turns: &[ConversationTurn],
    lineage: &[ConversationLineage],
    events: Vec<Vec<(i64, SessionEvent)>>,
    cursor: &mut Cursor,
) -> Vec<(Frame, String)> {
    let sessions = serving_sessions(lineage);
    cursor.events.resize(sessions.len().max(cursor.events.len()), 0);
    // Where each session is first named: its first lineage frame goes before
    // its first event.
    let first_named: Vec<usize> = sessions
        .iter()
        .map(|session| lineage.iter().position(|entry| &entry.session_id == session).unwrap_or(0))
        .collect();

    // Everything new, keyed by time. At one instant a decision goes before
    // the events it explains, and those before the turn they lead to.
    enum Item {
        Turn(u64),
        Lineage(usize),
        Event {
            session: usize,
            seq: i64,
            event: Box<SessionEvent>,
        },
    }
    let mut items: Vec<(u64, u8, usize, Item)> = Vec::new();
    for (index, turn) in turns.iter().enumerate().filter(|(_, t)| t.seq > cursor.turns) {
        items.push((millis(turn.at), 2, index, Item::Turn(turn.seq)));
    }
    for (index, entry) in lineage.iter().enumerate().skip(cursor.lineage) {
        items.push((millis(entry.at), 0, index, Item::Lineage(index)));
    }
    for (session, list) in events.into_iter().enumerate().take(sessions.len()) {
        // A session's events keep their store order, which is the cursor's:
        // an event stamped earlier than one stored before it (a recorder's
        // clock, a late write) is keyed at that one's time, never before it.
        let mut floor = 0;
        for (order, (seq, event)) in list.into_iter().enumerate() {
            if seq <= cursor.events[session] {
                continue;
            }
            let at = crate::handlers::sessions::event_timestamp_to_ms(event.timestamp()).max(floor);
            floor = at;
            items.push((
                at,
                1,
                order,
                Item::Event {
                    session,
                    seq,
                    event: Box::new(event),
                },
            ));
        }
    }
    items.sort_by_key(|(at, rank, order, item)| {
        let source = match item {
            Item::Event { session, .. } => *session,
            _ => 0,
        };
        (*at, *rank, source, *order)
    });

    let mut frames = Vec::new();
    let turn_frames = |through: u64, cursor: &mut Cursor, frames: &mut Vec<(Frame, String)>| {
        let after = cursor.turns;
        for turn in turns.iter().filter(|t| t.seq > after && t.seq <= through) {
            cursor.turns = turn.seq;
            frames.push((Frame::Turn(turn.clone()), cursor.encode()));
        }
    };
    let lineage_frames =
        |through: usize, cursor: &mut Cursor, frames: &mut Vec<(Frame, String)>| {
            while cursor.lineage <= through && cursor.lineage < lineage.len() {
                let entry = lineage[cursor.lineage].clone();
                cursor.lineage += 1;
                frames.push((Frame::Lineage(entry), cursor.encode()));
            }
        };
    for (_, _, _, item) in items {
        match item {
            // Turns and decisions keep their own order, whatever the clock says.
            Item::Turn(seq) => turn_frames(seq, cursor, &mut frames),
            Item::Lineage(index) => lineage_frames(index, cursor, &mut frames),
            Item::Event {
                session,
                seq,
                event,
            } => {
                lineage_frames(first_named[session], cursor, &mut frames);
                cursor.events[session] = seq;
                if !left_out(&event) {
                    let session_id = sessions[session].clone();
                    frames.push((Frame::Session { session_id, event }, cursor.encode()));
                }
            }
        }
    }
    frames
}

/// Read what is new in conversation `id` after `cursor` and fuse it. `full`
/// is set when a serving session had more events than one read takes.
async fn read(
    state: &AppState,
    tenant: &str,
    id: &str,
    cursor: &mut Cursor,
) -> ServerResult<(Vec<(Frame, String)>, bool)> {
    let (turns, lineage) = state.config.manager_conversations.stream_view(Some(tenant), id)?;
    let sessions = serving_sessions(&lineage);
    let mut events = Vec::with_capacity(sessions.len());
    let mut full = false;
    for (index, session) in sessions.iter().enumerate() {
        let after = cursor.events.get(index).copied().unwrap_or(0);
        let page = state
            .session_store
            .get_session_events_between(session, after, None, Some(EVENTS_PER_READ))
            .await
            .map_err(|error| {
                ServerError::Internal(format!("reading the events of session {session}: {error}"))
            })?;
        full |= page.len() >= EVENTS_PER_READ;
        events.push(page);
    }
    Ok((fuse(&turns, &lineage, events, cursor), full))
}

/// The conversation's frames as SSE events, from `cursor` on, following it
/// live. The stream ends when the conversation can no longer be read.
pub fn follow(
    state: AppState,
    tenant: String,
    id: String,
    cursor: Cursor,
) -> crate::handlers::sessions::SessionSseStream {
    struct Follow {
        state: AppState,
        tenant: String,
        id: String,
        cursor: Cursor,
        changes: tokio::sync::watch::Receiver<u64>,
        queue: VecDeque<Event>,
        read_now: bool,
        done: bool,
    }
    let mut changes = state.config.manager_conversations.subscribe_changes();
    changes.borrow_and_update();
    let follow = Follow {
        state,
        tenant,
        id,
        cursor,
        changes,
        queue: VecDeque::new(),
        read_now: true,
        done: false,
    };
    Box::pin(futures::stream::unfold(follow, |mut f| async move {
        loop {
            if let Some(event) = f.queue.pop_front() {
                return Some((Ok::<Event, Infallible>(event), f));
            }
            if f.done {
                return None;
            }
            if !f.read_now {
                tokio::select! {
                    _ = f.changes.changed() => {}
                    () = tokio::time::sleep(POLL) => {}
                }
            }
            match read(&f.state, &f.tenant, &f.id, &mut f.cursor).await {
                Ok((frames, full)) => {
                    f.read_now = full;
                    for (frame, frame_id) in frames {
                        match frame.data() {
                            Ok(data) => f.queue.push_back(
                                Event::default().event(frame.kind()).id(frame_id).data(data),
                            ),
                            Err(error) => tracing::warn!(
                                conversation = %f.id,
                                %error,
                                "a conversation stream frame could not be encoded; skipped"
                            ),
                        }
                    }
                }
                Err(ServerError::NotFound(_)) => f.done = true,
                Err(error) => {
                    f.read_now = false;
                    tracing::warn!(conversation = %f.id, %error, "reading the conversation stream; retrying");
                }
            }
        }
    }))
}

#[cfg(test)]
#[path = "manager_conversation_stream_tests.rs"]
mod tests;
