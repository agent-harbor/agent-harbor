// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory topic of an active session (Hub Hot-Path Performance,
//! HHP-M4; `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! The hub is a chat server: a session is a topic, its events are fanned out
//! to a changing set of subscribers, and late joiners resume by sequence
//! number. An [`ActiveSession`] is one topic and holds:
//!
//! - the session's live metadata ([`ActiveSessionMeta`]) behind a
//!   [`watch`] channel, so readers take an `Arc` snapshot without a lock shared
//!   with other sessions, and watchers (watch cards, the roster) are pushed
//!   changes instead of polling;
//! - a [`broadcast`] channel of [`Arc<EncodedEvent>`]: an event is stored once
//!   and its SSE frame is encoded once per redaction policy
//!   ([`EncodedEvent::frame`]), shared by every subscriber;
//! - a ring of the most recent events with monotonic per-session sequence
//!   numbers, bounded by count and by bytes, from which a reconnect or a late
//!   joiner resumes ([`ActiveSession::subscribe`]);
//! - the slot of the session's recording writer and the byte offset of its last
//!   durable event (owned by ingest, HHP-M5);
//! - the session's prevented-halts level (`specs/Prevented-Halts-Metric.md`
//!   PHM-AREQ1), folded over every event the topic publishes, so a follower
//!   takes it from the topic instead of reading the history before its
//!   cursor ([`ActiveSession::seed_prevented_halts`]).
//!
//! [`ActiveSessions`] is the sharded map of topics (no registry-wide lock): the
//! roster of active sessions (HHP-M3) is its entries.
//!
//! # Ownership
//!
//! Who does what to a topic. Code outside these owners only reads.
//!
//! | Part                         | Owner (milestone)                         | How                                                                                       |
//! |------------------------------|-------------------------------------------|-------------------------------------------------------------------------------------------|
//! | The map                      | `DatabaseSessionStore` (one per process, shared with its background store) | reached through `SessionStore::active_sessions()`                                         |
//! | Entering a topic             | whoever first sees the session active: its first appended event (ingest, HHP-M5) or its creation/registration (roster, HHP-M3) | [`ActiveSessions::get_or_enter`] only, never an insert of one's own, so a topic exists once; `next_seq` is [`SEQ_UNKNOWN`] when the stored event count is not at hand (never a guess such as 1) |
//! | Evicting a topic             | the fan-out (HHP-M4): a periodic task      | [`ActiveSessions::evict_ended`]; [`ActiveSessions::remove`] only when the session is deleted |
//! | Metadata                     | the store's session update path (HHP-M3)   | [`ActiveSession::set_session`] / [`ActiveSession::update_meta`]                            |
//! | Publishing events            | the store (HHP-M4): its append path, and its `publish_session_event_at` for uploads, which ingest calls | The store fixes the topic's [`Numbering`] from the session row ([`ActiveSession::fix_numbering`]). A store-numbered topic: [`ActiveSession::publish_as`] at the store's per-session sequence number (it sequences an unsequenced topic; a disagreement renumbers it and is an error). A producer-numbered topic (a direct session): [`ActiveSession::publish_producer`] at an upload's `event_idx`, and `publish_as` for the hub's own events, which get `p.k` ids; [`ActiveSession::sequence_producer_from`] numbers one entered after a restart. A gap, a source change or [`ActiveSession::producer_restarted`] (ingest, on a generation change) turns it history-only for good. One publisher order per session, nothing else publishes |
//! | Subscribing                  | followers: SSE, watch cards (HHP-M4)       | [`ActiveSession::subscribe`], [`ActiveSession::watch_meta`]                                |
//! | Writer slot, durable offset  | ingest (HHP-M5)                            | [`ActiveSession::set_writer`], [`ActiveSession::advance_durable_offset`]                   |
//! | Ingest slot                  | ingest (HHP-M5): its contents and their invalidation | [`ActiveSession::ingest`] ([`crate::ingest_facts`]): the routes that change a fact (generation, direct origin, finalize, truncation) invalidate it, which bumps its version |
//!
//! # Locks: what may be held across what
//!
//! Every lock in this module is a short leaf lock: nothing is awaited, no
//! I/O is done and no other lock of this module is taken while one is held,
//! with the single exception of the writer (last item).
//! - The topic's fan-out mutex ([`ActiveSession::publish`],
//!   [`ActiveSession::subscribe`]): held for a push, a broadcast `send` (which
//!   does not block) or a ring copy. Never across `.await`, I/O, or another
//!   topic. The publisher never waits for a subscriber: one that falls behind
//!   the channel is told so ([`Delivery::Lagged`]) and resumes from the ring
//!   or from history. A push also folds the event into the topic's
//!   prevented-halts level, which takes the fold's own leaf mutex
//!   (`ah_analytics`), never one of this module's.
//! - An event's frame cache ([`EncodedEvent::frame`]): the encoder runs
//!   outside it.
//! - The metadata `watch`: the closures given to
//!   [`ActiveSession::update_meta`] run under its lock; they only assign
//!   fields, and never block or touch another topic.
//! - [`ActiveSessions`] shard guards: never held across `.await`; the map
//!   hands out `Arc<ActiveSession>`. The `init` closure of
//!   [`ActiveSessions::get_or_enter`] runs under its shard's lock: it builds
//!   values from what the caller already holds, and never blocks, awaits, or
//!   calls back into the map (that would deadlock on the shard).
//! - The writer slot's mutex ([`ActiveSession::writer`],
//!   [`ActiveSession::set_writer`]) guards only the `Option` of the handle: it
//!   is held to clone or swap the `Arc`, on any thread. The **writer's own**
//!   `Mutex<AhrWriter>` is locked **only on the blocking pool** (or a
//!   writer's dedicated thread), never on a Tokio worker, because it is held
//!   across file I/O and `fsync`. A closed writer is dropped (it syncs) after
//!   every lock is released.
//! - The ingest slot's mutex ([`ActiveSession::ingest`],
//!   [`crate::ingest_facts::IngestSlot`]): a leaf lock held only to copy or
//!   replace the facts; never across `.await` or I/O, and never taken while
//!   the fan-out mutex is held. Every invalidation bumps its version, which
//!   an append re-checks under the session's events lock before it writes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ah_recorder::writer::AhrWriter;
use ah_rest_api_contract::Session;
use ah_rest_api_contract::redaction::RedactionPolicy;
use axum::body::Bytes;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use tokio::sync::{broadcast, watch};

use ah_rest_api_contract::{SessionEvent, SessionLogLevel};

/// A session's event sequence number: 1 for its first event, then +1 per
/// event, never reused. It is the SSE `id` a follower resumes from.
pub type EventSeq = u64;

/// The `next_seq` of a topic entered without knowing how many events the
/// session already has (restored at startup, or first seen after a restart,
/// where counting would need a query). Such a topic is *unsequenced*: its
/// subscribers read all their history from the log, and the publish path
/// sets the real next sequence number once, from the durable log, before
/// the topic's first publish ([`ActiveSession::sequence_from`]).
pub const SEQ_UNKNOWN: EventSeq = 0;

/// Where an event stands in its session's stream: the SSE `id` a follower
/// holds and resumes after (`Last-Event-ID`, `?after=`).
///
/// `seq` is the session's sequence number. `sub` is 0 for an event that has
/// one; the hub's own events on a topic numbered by an uploading daemon
/// (HHP-M4, a *producer* topic) get the `seq` of the producer event they
/// follow and `sub` = 1, 2, ... after it. Ids are ordered by `(seq, sub)`.
/// Written `"seq"` when `sub` is 0, else `"seq.sub"`; opaque to clients,
/// which only echo it back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId {
    pub seq: EventSeq,
    pub sub: u32,
}

impl EventId {
    pub const fn new(seq: EventSeq, sub: u32) -> Self {
        Self { seq, sub }
    }
}

impl From<EventSeq> for EventId {
    fn from(seq: EventSeq) -> Self {
        Self { seq, sub: 0 }
    }
}

impl std::fmt::Display for EventId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.sub == 0 {
            write!(f, "{}", self.seq)
        } else {
            write!(f, "{}.{}", self.seq, self.sub)
        }
    }
}

/// An SSE id that is not `"seq"` or `"seq.sub"` (both decimal, no sign).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventIdParseError;

impl std::fmt::Display for EventIdParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an event id is a sequence number, optionally followed by '.' and a sub-number")
    }
}

impl std::error::Error for EventIdParseError {}

/// `text` as a decimal number: digits only (no sign, no space), in range.
fn decimal<T: std::str::FromStr>(text: &str) -> Option<T> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

impl std::str::FromStr for EventId {
    type Err = EventIdParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (seq, sub) = match text.split_once('.') {
            Some((seq, sub)) => (seq, Some(sub)),
            None => (text, None),
        };
        let seq = decimal(seq).ok_or(EventIdParseError)?;
        let sub = match sub {
            Some(sub) => decimal(sub).ok_or(EventIdParseError)?,
            None => 0,
        };
        Ok(Self { seq, sub })
    }
}

/// How a topic's events are numbered (HHP-M4). Fixed by the topic's first
/// publish and never changed while the topic lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbering {
    /// The store numbers every event (`session_events.seq`): a session the
    /// hub drives. Ids are `seq` alone.
    Store,
    /// The uploading daemon numbers the session's events (an uploaded
    /// AgentEvent's `event_idx`): a direct session. Its events' ids are
    /// `seq`; the hub's own events on it are `p.k`, with `p` the producer
    /// event they follow and `k` their store number.
    Producer,
}

/// Why a topic serves its followers from history only: its numbering cannot
/// be trusted to match history's, so it keeps no ring and broadcasts nothing,
/// and followers read the session's log (counted by reason as
/// `ah_hub_topic_history_only_total`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryOnlyReason {
    /// The hub's own event was numbered below an event the topic already
    /// published (a restart's floor was wrong).
    Gap,
    /// Producer frames reached a topic the store numbers (an odd import).
    SourceChanged,
    /// The producer's numbering restarted (a new recording generation).
    ProducerRestarted,
}

impl HistoryOnlyReason {
    /// The `reason` label of `ah_hub_topic_history_only_total`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gap => "gap",
            Self::SourceChanged => "source_changed",
            Self::ProducerRestarted => "producer_restarted",
        }
    }
}

/// How often the server sweeps ended topics ([`ActiveSessions::spawn_eviction`]).
pub const EVICTION_INTERVAL: Duration = Duration::from_secs(30);

/// Events dropped from a lagging subscriber's channel, over the process'
/// life (HHP-M4 F6: slow consumers are counted, never silently dropped).
static LAGGED_SUBSCRIPTIONS: AtomicU64 = AtomicU64::new(0);
/// Frames encoded by [`EncodedEvent::frame`], over the process' life (the
/// encode-once check of HHP-M4).
static FRAME_ENCODINGS: AtomicU64 = AtomicU64::new(0);

/// Topics renumbered by [`ActiveSession::publish_as`] because the store's
/// sequence number disagreed with the topic's, over the process' life.
static TOPIC_RENUMBERS: AtomicU64 = AtomicU64::new(0);

fn count_lagged() {
    LAGGED_SUBSCRIPTIONS.fetch_add(1, Ordering::Relaxed);
    ah_hub_metrics::hub().topic_lagged_subscriptions_total.with(&[]).inc();
}

/// How many times a subscription has reported [`Delivery::Lagged`].
pub fn lagged_subscriptions_total() -> u64 {
    LAGGED_SUBSCRIPTIONS.load(Ordering::Relaxed)
}

/// How many times [`ActiveSession::publish_as`] renumbered a topic (always a
/// bug in whoever sequenced it; each is also logged as an error).
pub fn topic_renumbers_total() -> u64 {
    TOPIC_RENUMBERS.load(Ordering::Relaxed)
}

/// How many SSE frames have been encoded, across all topics.
pub fn frame_encodings_total() -> u64 {
    FRAME_ENCODINGS.load(Ordering::Relaxed)
}

/// The recording writer a topic owns (HHP-M5). The same handle type the
/// [`crate::ahr_events::AhrEventWriterRegistry`] caches today, so ingest can
/// move a writer into its topic without changing the writer. Its `Mutex` is
/// locked only on the blocking pool, never on a Tokio worker (module docs,
/// "Locks").
pub type ActiveSessionWriter = Arc<Mutex<AhrWriter>>;

/// The bounds of a topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveSessionConfig {
    /// The most events the ring keeps.
    pub ring_max_events: usize,
    /// The most bytes (by [`EncodedEvent::size_hint`]) the ring keeps. The
    /// newest event is always kept, even when it alone exceeds this.
    pub ring_max_bytes: usize,
    /// The broadcast channel's capacity, in events. A subscriber further
    /// behind than this is told [`Delivery::Lagged`] and resumes from the
    /// ring, which is the bound that holds the bytes.
    pub channel_capacity: usize,
    /// How long a topic stays in [`ActiveSessions`] after its session ends
    /// (reconnecting followers resume from its ring meanwhile).
    pub linger_after_end: Duration,
}

impl Default for ActiveSessionConfig {
    fn default() -> Self {
        Self {
            ring_max_events: 4096,
            ring_max_bytes: 4 * 1024 * 1024,
            channel_capacity: 1024,
            linger_after_end: Duration::from_secs(300),
        }
    }
}

/// An accepted event with its sequence number, stored once and shared by the
/// ring and every subscriber.
#[derive(Debug)]
pub struct EncodedEvent {
    id: EventId,
    /// The topic's numbering this `seq` belongs to ([`Fanout::epoch`]).
    epoch: u64,
    /// Sent only to move subscribers to a new epoch; never delivered.
    marker: bool,
    event: SessionEvent,
    size_hint: usize,
    /// The encoded SSE `data` payload per redaction policy; a handful of
    /// policies at most, so a short list.
    frames: Mutex<Vec<(RedactionPolicy, Bytes)>>,
    /// The publication of the session's prevented-halts level after this
    /// event, when the event changed the level the topic knows
    /// ([`TopicPreventedHalts`]); folded once, at the push, for every
    /// follower.
    prevented_halts: Option<SessionEvent>,
}

impl EncodedEvent {
    fn new(id: EventId, epoch: u64, event: SessionEvent, size_hint: usize) -> Self {
        Self {
            id,
            epoch,
            marker: false,
            event,
            size_hint,
            frames: Mutex::new(Vec::new()),
            prevented_halts: None,
        }
    }

    /// The publication of the session's prevented-halts level to send after
    /// this event: `Some` only when the event changed the level, and only on
    /// a topic that knows the level ([`ActiveSession::seed_prevented_halts`]).
    pub fn prevented_halts_after(&self) -> Option<&SessionEvent> {
        self.prevented_halts.as_ref()
    }

    /// The event's id, its SSE `id`.
    pub fn id(&self) -> EventId {
        self.id
    }

    /// The event's sequence number (its id's `seq`).
    pub fn seq(&self) -> EventSeq {
        self.id.seq
    }

    pub fn event(&self) -> &SessionEvent {
        &self.event
    }

    /// The bytes this event is accounted for in the ring (the size the
    /// publisher gave: the appended record's length, or an estimate).
    pub fn size_hint(&self) -> usize {
        self.size_hint
    }

    /// The event's SSE payload for `policy`, encoded by `encode` the first
    /// time it is asked for and shared afterwards. Concurrent first callers
    /// may both encode; one result is kept.
    pub fn frame(
        &self,
        policy: RedactionPolicy,
        encode: impl FnOnce(&SessionEvent, RedactionPolicy) -> Bytes,
    ) -> Bytes {
        if let Some(frame) = self.cached_frame(policy) {
            return frame;
        }
        let encoded = encode(&self.event, policy);
        FRAME_ENCODINGS.fetch_add(1, Ordering::Relaxed);
        let mut frames = lock(&self.frames);
        if let Some((_, frame)) = frames.iter().find(|(p, _)| *p == policy) {
            return frame.clone();
        }
        frames.push((policy, encoded.clone()));
        encoded
    }

    fn cached_frame(&self, policy: RedactionPolicy) -> Option<Bytes> {
        lock(&self.frames).iter().find(|(p, _)| *p == policy).map(|(_, f)| f.clone())
    }
}

/// A session's live metadata: what the roster, the list and watch cards read.
#[derive(Clone, Debug)]
pub struct ActiveSessionMeta {
    /// The public session row, as last stored.
    pub session: Arc<Session>,
    /// When the topic last published an event.
    pub last_event_at: Option<DateTime<Utc>>,
    /// Events published to the topic since it was entered.
    pub events_published: u64,
    /// When the session reached a terminal status, as the topic saw it
    /// ([`ActiveSession::update_meta`]); the topic is evicted
    /// [`ActiveSessionConfig::linger_after_end`] after it.
    pub ended: Option<Instant>,
    /// What the roster (HHP-M3, [`crate::roster`]) projects `session` from:
    /// the stored row, the folded recording summary and the owning team.
    /// Written only by the roster's feeds.
    pub roster: crate::roster::RosterFacts,
}

impl ActiveSessionMeta {
    pub fn new(session: Session) -> Self {
        let ended = session.status.is_terminal().then(Instant::now);
        Self {
            session: Arc::new(session),
            last_event_at: None,
            events_published: 0,
            ended,
            roster: crate::roster::RosterFacts::default(),
        }
    }
}

/// What a subscriber receives.
#[derive(Clone, Debug)]
pub enum Delivery {
    /// The next event, in sequence order, never one already delivered.
    Event(Arc<EncodedEvent>),
    /// The subscriber fell behind and the channel dropped events. It has
    /// every event up to and including `after` (or none, if `None`); it
    /// resumes with [`ActiveSession::subscribe`]`(after)`, which serves the
    /// ring and names the gap to read from history.
    Lagged { after: Option<EventId> },
}

/// Events a new subscription must read from history before its backlog:
/// those with `after < id <= through` (`after = None`: from the session's
/// first event; `through = None`: open-ended, every event the log holds,
/// which is what an unsequenced topic answers). The ring holds every event
/// after `through`. Empty ranges are never returned. After reading it, the subscriber calls
/// [`Subscription::mark_delivered`] with the last sequence number it read,
/// so live events the read already covered are dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryGap {
    pub after: Option<EventId>,
    pub through: Option<EventId>,
}

/// A subscription to a topic, taken atomically with the ring snapshot: the
/// subscriber reads `history` (if any), then `backlog`, then
/// [`Subscription::recv`], and sees every event once, in order.
pub struct Subscription {
    /// Older events the ring no longer covers, to read from history.
    pub history: Option<HistoryGap>,
    /// Events from the ring after the subscriber's cursor.
    pub backlog: Vec<Arc<EncodedEvent>>,
    /// The cursor named a sequence number the topic has not published (a
    /// stale or foreign `Last-Event-ID`). It was treated as the latest
    /// published one, so live events still arrive; the caller should tell
    /// the client to resync.
    pub cursor_ahead: bool,
    /// The topic serves its followers from history only: `history` is
    /// open-ended, and the follower reads the session's log instead.
    pub history_only: Option<HistoryOnlyReason>,
    /// The publication of the session's prevented-halts level after the last
    /// event of `history` and `backlog`, taken under the same lock as them:
    /// the level a follower publishes once it has sent them, before its live
    /// events (each of which carries the level after it when it changed it,
    /// [`EncodedEvent::prevented_halts_after`]). `None` when the topic does
    /// not know the level, or when `history` is open-ended (its end is not
    /// the topic's latest event, so no level matches it).
    pub prevented_halts: Option<SessionEvent>,
    rx: broadcast::Receiver<Arc<EncodedEvent>>,
    /// The topic's numbering when the subscription was taken: an event of
    /// another ([`ActiveSession::publish_as`] renumbered the topic) is
    /// reported as [`Delivery::Lagged`], since its `seq` is not comparable.
    epoch: u64,
    /// The last id handed to the subscriber (from the backlog, or the cursor
    /// it named); later deliveries at or below it are dropped.
    last: Option<EventId>,
}

impl Subscription {
    /// The next live delivery; `None` when the topic is gone.
    pub async fn recv(&mut self) -> Option<Delivery> {
        loop {
            match self.rx.recv().await {
                Ok(event) => {
                    if event.epoch != self.epoch {
                        // Renumbered, or turned history-only: the cursor
                        // means nothing on this channel any more. Later
                        // events of the new numbering are compared with each
                        // other.
                        self.epoch = event.epoch;
                        count_lagged();
                        return Some(Delivery::Lagged { after: self.last });
                    }
                    if event.marker {
                        continue;
                    }
                    if self.last.is_some_and(|last| event.id <= last) {
                        continue;
                    }
                    self.last = Some(event.id);
                    return Some(Delivery::Event(event));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    count_lagged();
                    tracing::info!(
                        skipped,
                        after = ?self.last,
                        "active session subscriber lagged; it resumes from the ring or history"
                    );
                    return Some(Delivery::Lagged { after: self.last });
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// The last id delivered (or named as the cursor).
    pub fn last_id(&self) -> Option<EventId> {
        self.last
    }

    /// Record that the subscriber has had every event up to `id` (from a
    /// history read), so live deliveries at or below it are dropped.
    pub fn mark_delivered(&mut self, id: EventId) {
        self.last = Some(self.last.map_or(id, |last| last.max(id)));
    }
}

/// The session's prevented-halts level as a topic knows it
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1, § "Publication of the
/// leaves"): the one fold, [`ah_analytics::SessionPreventedHalts`], over every
/// event of the session up to the topic's latest. The topic owns it so a
/// follower never reads the history before its cursor to learn the level.
#[derive(Debug)]
pub struct TopicPreventedHalts {
    fold: ah_analytics::SessionPreventedHalts,
    /// The newest timestamp folded, which stamps a snapshot's publication.
    timestamp: u64,
}

impl TopicPreventedHalts {
    /// Nothing folded: the level of a session with no events.
    fn new(session_id: &str) -> Self {
        Self {
            fold: ah_analytics::SessionPreventedHalts::new(session_id),
            timestamp: 0,
        }
    }

    /// `events`, a session's events from its first, folded: the seed of a
    /// topic entered mid-session ([`ActiveSession::seed_prevented_halts`]).
    /// Folded by the caller, outside the topic's lock.
    pub fn of_history(session_id: &str, events: &[SessionEvent]) -> Self {
        let mut halts = Self::new(session_id);
        for event in events {
            halts.timestamp = halts.timestamp.max(event.timestamp());
            halts.fold.fold(event);
        }
        halts
    }

    /// Fold `event`; the publication to send after it when the level changed.
    fn publish_after(&mut self, event: &SessionEvent) -> Option<SessionEvent> {
        self.timestamp = self.timestamp.max(event.timestamp());
        self.fold.publish_after(event)
    }

    /// The publication of the level folded so far.
    fn publication(&self) -> SessionEvent {
        self.fold.publication(self.timestamp)
    }
}

struct Fanout {
    /// The sequence number the next published event gets;
    /// [`SEQ_UNKNOWN`] while the topic is unsequenced.
    next_seq: EventSeq,
    /// Bumped each time [`ActiveSession::publish_as`] renumbers the topic.
    epoch: u64,
    /// The id of the latest published event.
    last_id: Option<EventId>,
    /// The largest id known to exist that the ring does not hold (an event
    /// from before the topic was entered or renumbered, or one evicted):
    /// every event after it is in the ring.
    floor: Option<EventId>,
    ring: VecDeque<Arc<EncodedEvent>>,
    ring_bytes: usize,
    /// How the topic is numbered; `None` until its first publish fixes it.
    numbering: Option<Numbering>,
    /// Set once the topic serves followers from history only, for good.
    history_only: Option<HistoryOnlyReason>,
    /// A producer topic's latest producer sequence number (`None`: none
    /// known yet).
    producer_last: Option<EventSeq>,
    /// The session's prevented-halts level over every event up to the
    /// topic's latest; `None` while the topic does not know the events
    /// before it was entered (or renumbered) and nobody seeded it
    /// ([`Fanout::known_halts`]).
    halts: Option<TopicPreventedHalts>,
}

impl Fanout {
    /// Serve followers from history only, for good: empty the ring, stop
    /// publishing, and move every subscriber to a new epoch (a marker they
    /// never see), so each is told it lagged and resubscribes into history.
    fn turn_history_only(
        &mut self,
        session_id: &str,
        tx: &broadcast::Sender<Arc<EncodedEvent>>,
        reason: HistoryOnlyReason,
    ) {
        if self.history_only.is_some() {
            return;
        }
        tracing::info!(
            session_id,
            reason = reason.as_str(),
            "active session serves its followers from history only"
        );
        ah_hub_metrics::hub().topic_history_only_total.with(&[reason.as_str()]).inc();
        self.history_only = Some(reason);
        self.halts = None;
        self.epoch += 1;
        self.ring.clear();
        self.ring_bytes = 0;
        let mut marker = EncodedEvent::new(
            self.last_id.unwrap_or_default(),
            self.epoch,
            SessionEvent::log(SessionLogLevel::Debug, String::new(), None, 0),
            0,
        );
        marker.marker = true;
        let _ = tx.send(Arc::new(marker));
    }

    /// An event that is not stored or broadcast (a history-only topic's).
    fn unpublished(&self, id: EventId, event: SessionEvent, size_hint: usize) -> Arc<EncodedEvent> {
        Arc::new(EncodedEvent::new(id, self.epoch, event, size_hint))
    }

    /// The topic's prevented-halts level, if it knows it. A sequenced topic
    /// that has published nothing and knows of no event before its next one
    /// (no floor) holds the session from its first event, so its level is
    /// known: nothing folded yet. That is the same claim the ring makes to a
    /// subscriber (no history gap), so the level and the ring agree. An
    /// unsequenced topic knows nothing of the log, and any other topic knows
    /// the level only once seeded ([`ActiveSession::seed_prevented_halts`]).
    fn known_halts(&mut self, session_id: &str) -> Option<&mut TopicPreventedHalts> {
        if self.halts.is_none()
            && self.history_only.is_none()
            && self.next_seq != SEQ_UNKNOWN
            && self.last_id.is_none()
            && self.floor.is_none()
        {
            self.halts = Some(TopicPreventedHalts::new(session_id));
        }
        self.halts.as_mut()
    }

    /// The floor of a topic whose next event gets `next_seq`: the log holds
    /// the events before it.
    fn floor_before(next_seq: EventSeq) -> Option<EventId> {
        (next_seq > 1).then(|| EventId::from(next_seq - 1))
    }

    /// Number `event` with `next_seq`, push it to the ring within its bounds
    /// and broadcast it. Called with the topic's lock held, so a concurrent
    /// `subscribe` sees the event either in its ring snapshot or on its
    /// channel, never both and never neither.
    fn push(
        &mut self,
        session_id: &str,
        config: &ActiveSessionConfig,
        tx: &broadcast::Sender<Arc<EncodedEvent>>,
        event: SessionEvent,
        size_hint: usize,
    ) -> Arc<EncodedEvent> {
        let id = EventId::from(self.next_seq);
        self.next_seq += 1;
        self.push_id(session_id, config, tx, id, event, size_hint)
    }

    /// [`Fanout::push`] at a given id, which the caller has checked is past
    /// every id the topic published.
    fn push_id(
        &mut self,
        session_id: &str,
        config: &ActiveSessionConfig,
        tx: &broadcast::Sender<Arc<EncodedEvent>>,
        id: EventId,
        event: SessionEvent,
        size_hint: usize,
    ) -> Arc<EncodedEvent> {
        // Folded under the topic's lock, with the push: the level a
        // subscription snapshots ([`ActiveSession::subscribe`]) is then always
        // the level after the ring's latest event.
        let halts = self.known_halts(session_id).and_then(|halts| halts.publish_after(&event));
        let mut encoded = EncodedEvent::new(id, self.epoch, event, size_hint);
        encoded.prevented_halts = halts;
        let encoded = Arc::new(encoded);
        self.last_id = Some(id);
        self.ring_bytes += size_hint;
        self.ring.push_back(Arc::clone(&encoded));
        while self.ring.len() > 1
            && (self.ring.len() > config.ring_max_events || self.ring_bytes > config.ring_max_bytes)
        {
            if let Some(old) = self.ring.pop_front() {
                self.ring_bytes -= old.size_hint;
                self.floor = self.floor.max(Some(old.id));
            }
        }
        // `send` does not block; an error only means there is no subscriber.
        let _ = tx.send(Arc::clone(&encoded));
        encoded
    }
}

/// The in-memory topic of one active session. See the module documentation.
pub struct ActiveSession {
    id: Arc<str>,
    config: ActiveSessionConfig,
    meta: watch::Sender<Arc<ActiveSessionMeta>>,
    fanout: Mutex<Fanout>,
    tx: broadcast::Sender<Arc<EncodedEvent>>,
    durable_offset: AtomicU64,
    /// The recording writer (HHP-M5's ground). This `std` mutex guards only
    /// the `Option`: it is held to clone or swap the `Arc`, never across
    /// anything else. The writer's own `Mutex<AhrWriter>` is locked ONLY on
    /// the blocking pool (`spawn_blocking`, or a writer's dedicated thread),
    /// never on a Tokio worker: it is held across file I/O and `fsync`.
    writer: Mutex<Option<ActiveSessionWriter>>,
    /// Bumped each time an event reaches the session's recording through the
    /// store (an upload, or the hub's own event mirrored there), so a reader
    /// that follows the recording (the legacy stream's tail) reads it at once
    /// instead of on its next poll. A `watch`: a bump between two reads is
    /// never missed.
    recorded: watch::Sender<u64>,
    /// The session's latest cache-warmth estimate (HHP-M4 F7), routed here
    /// from the tracker's one channel ([`ActiveSessions::spawn_warmth_router`]);
    /// its own channel, so a publish does not wake warmth watchers.
    warmth: watch::Sender<Option<Arc<ah_rest_api_contract::SessionCacheWarmthEvent>>>,
    /// What a recording append needs to know about the session (HHP-M5,
    /// owned by ingest: [`crate::ingest_facts`]).
    ingest: crate::ingest_facts::IngestSlot,
    /// The session's launcher on record in an organization, once read
    /// (HHP-M6, [`crate::handlers::sessions::session_launchers_in_org`]):
    /// `(org_id, launcher)`. The store writes a launcher once (a task's
    /// creator, a direct session's first registration) and never changes it,
    /// so what is kept here never goes stale.
    launcher: std::sync::OnceLock<(String, Option<String>)>,
}

impl std::fmt::Debug for ActiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveSession")
            .field("id", &self.id)
            .field("next_seq", &lock(&self.fanout).next_seq)
            .field("durable_offset", &self.durable_offset())
            .finish_non_exhaustive()
    }
}

impl ActiveSession {
    /// A topic whose next event gets `next_seq` (1 for a new session; the
    /// count of stored events plus one for a session already under way;
    /// [`SEQ_UNKNOWN`] when that count is not at hand).
    pub fn new(meta: ActiveSessionMeta, next_seq: EventSeq, config: ActiveSessionConfig) -> Self {
        let (tx, _) = broadcast::channel(config.channel_capacity.max(1));
        let id = Arc::from(meta.session.id.as_str());
        let (meta, _) = watch::channel(Arc::new(meta));
        Self {
            id,
            config,
            meta,
            fanout: Mutex::new(Fanout {
                next_seq,
                epoch: 0,
                last_id: None,
                floor: Fanout::floor_before(next_seq),
                ring: VecDeque::new(),
                ring_bytes: 0,
                numbering: None,
                history_only: None,
                producer_last: None,
                halts: None,
            }),
            tx,
            durable_offset: AtomicU64::new(0),
            writer: Mutex::new(None),
            recorded: watch::channel(0).0,
            warmth: watch::channel(None).0,
            ingest: crate::ingest_facts::IngestSlot::default(),
            launcher: std::sync::OnceLock::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn config(&self) -> ActiveSessionConfig {
        self.config
    }

    /// A snapshot of the live metadata.
    pub fn meta(&self) -> Arc<ActiveSessionMeta> {
        self.meta.borrow().clone()
    }

    /// A receiver told of every metadata change.
    pub fn watch_meta(&self) -> watch::Receiver<Arc<ActiveSessionMeta>> {
        self.meta.subscribe()
    }

    /// Change the live metadata. Marks the topic ended when the session's
    /// status becomes terminal (and un-ends it if it leaves one).
    pub fn update_meta(&self, change: impl FnOnce(&mut ActiveSessionMeta)) {
        self.meta.send_modify(|current| {
            let meta = Arc::make_mut(current);
            change(meta);
            match (meta.session.status.is_terminal(), meta.ended) {
                (true, None) => meta.ended = Some(Instant::now()),
                (false, Some(_)) => meta.ended = None,
                _ => {}
            }
        });
    }

    /// Replace the public session row.
    pub fn set_session(&self, session: Session) {
        self.update_meta(|meta| meta.session = Arc::new(session));
    }

    /// Accept `event`: give it the next sequence number, push it to the ring
    /// and broadcast it, without waiting for any subscriber. `size_hint` is
    /// the bytes it is accounted for in the ring (the appended record's
    /// length, or an estimate).
    ///
    /// The topic must be sequenced ([`ActiveSession::sequence_from`]) first.
    /// Publishing to an unsequenced topic is a bug in the publish path: it is
    /// logged, and numbering starts at 1.
    pub fn publish(&self, event: SessionEvent, size_hint: usize) -> Arc<EncodedEvent> {
        let encoded = {
            let mut fanout = lock(&self.fanout);
            if fanout.next_seq == SEQ_UNKNOWN {
                tracing::error!(
                    session_id = %self.id,
                    "published to an unsequenced active session; numbering from 1"
                );
                fanout.next_seq = 1;
            }
            fanout.push(&self.id, &self.config, &self.tx, event, size_hint)
        };
        self.published();
        encoded
    }

    /// [`ActiveSession::publish`] for a publisher that knows the event's
    /// sequence number: the store's append path, which numbers a session's
    /// events itself (its per-session `seq`, the position the history read
    /// serves the event at). An unsequenced topic is sequenced from `seq`.
    ///
    /// Publishing again an event the ring holds at `seq` returns it and
    /// changes nothing (a retried delivery projection).
    ///
    /// A sequenced topic whose next number is not `seq` was sequenced wrongly
    /// (or missed events): its numbering would disagree with history's, so a
    /// reconnect would get duplicates or a gap. It is renumbered instead:
    /// the ring is emptied (its numbers are wrong), numbering continues at
    /// `seq`, and every existing subscriber is told it lagged and resumes
    /// from history. Logged as an error and counted
    /// ([`topic_renumbers_total`]).
    pub fn publish_as(
        &self,
        seq: EventSeq,
        event: SessionEvent,
        size_hint: usize,
    ) -> Arc<EncodedEvent> {
        let seq = seq.max(1);
        let encoded = {
            let mut fanout = lock(&self.fanout);
            if fanout.history_only.is_some() {
                return fanout.unpublished(EventId::from(seq), event, size_hint);
            }
            match *fanout.numbering.get_or_insert(Numbering::Store) {
                Numbering::Store => {}
                Numbering::Producer => {
                    drop(fanout);
                    return self.publish_hub(seq, event, size_hint);
                }
            }
            if fanout.next_seq == SEQ_UNKNOWN {
                fanout.next_seq = seq;
                fanout.floor = Fanout::floor_before(seq);
            } else if let Some(published) = fanout
                .ring
                .iter()
                .rev()
                .find(|e| e.id == EventId::from(seq))
                .filter(|e| e.event == event)
                .map(Arc::clone)
            {
                // A retried publish of an event the topic already has (a
                // delivery projection re-run after a later step failed).
                return published;
            } else if fanout.next_seq != seq {
                TOPIC_RENUMBERS.fetch_add(1, Ordering::Relaxed);
                ah_hub_metrics::hub().topic_renumbers_total.with(&[]).inc();
                tracing::error!(
                    session_id = %self.id,
                    topic_next_seq = fanout.next_seq,
                    store_seq = seq,
                    "active session numbering disagreed with the store's; renumbered"
                );
                fanout.next_seq = seq;
                fanout.epoch += 1;
                fanout.last_id = None;
                fanout.floor = Fanout::floor_before(seq);
                fanout.ring.clear();
                fanout.ring_bytes = 0;
                // The topic missed events or was numbered wrongly, so its
                // level may lack some too: unknown until the store seeds it
                // again.
                fanout.halts = None;
            }
            fanout.push(&self.id, &self.config, &self.tx, event, size_hint)
        };
        self.published();
        encoded
    }

    /// Publish an event its producer numbered `seq` (an uploaded AgentEvent's
    /// `event_idx`) to a producer topic; its id is `seq`. A topic not yet
    /// numbered becomes a producer topic. Returns `None` when the event was
    /// not published:
    /// - a retransmission (`seq` at or below the latest producer event); the
    ///   ring's copy is returned when it still holds it;
    /// - the topic turned (or was) history-only: the numbering skipped
    ///   (`Gap`), or the store numbers this topic (`SourceChanged`).
    pub fn publish_producer(
        &self,
        seq: EventSeq,
        event: SessionEvent,
        size_hint: usize,
    ) -> Option<Arc<EncodedEvent>> {
        let seq = seq.max(1);
        let encoded = {
            let mut fanout = lock(&self.fanout);
            if fanout.history_only.is_some() {
                return None;
            }
            if *fanout.numbering.get_or_insert(Numbering::Producer) == Numbering::Store {
                fanout.turn_history_only(&self.id, &self.tx, HistoryOnlyReason::SourceChanged);
                return None;
            }
            match fanout.producer_last {
                Some(last) if seq <= last => {
                    return fanout.ring.iter().rev().find(|e| e.id == EventId::from(seq)).cloned();
                }
                // A later number, contiguous or not: an uploader may number
                // every frame it sends, not only the events (the in-VM
                // uploader, an import), and history gives each upload the
                // same `event_idx`, so ids still agree.
                Some(_) => {}
                None => {
                    // The first producer event this topic sees: everything
                    // before it (and the hub's events after its predecessor)
                    // is the log's, unless the topic is new and saw none.
                    if seq > 1 && fanout.last_id.is_none() {
                        fanout.floor = fanout.floor.max(Some(EventId::new(seq - 1, u32::MAX)));
                    }
                }
            }
            fanout.producer_last = Some(seq);
            fanout.next_seq = seq + 1;
            fanout.push_id(
                &self.id,
                &self.config,
                &self.tx,
                EventId::from(seq),
                event,
                size_hint,
            )
        };
        self.published();
        Some(encoded)
    }

    /// Publish one of the hub's own events, the store's `store_seq`-th, to a
    /// producer topic: its id is `p.k` with `p` the latest producer event
    /// (0 before any) and `k` = `store_seq`, so it sorts after everything
    /// published and history rebuilds the same id from the anchor `p` stored
    /// with the event ([`EncodedEvent::id`]'s `seq`). Called by
    /// [`ActiveSession::publish_as`] on a producer topic.
    fn publish_hub(
        &self,
        store_seq: EventSeq,
        event: SessionEvent,
        size_hint: usize,
    ) -> Arc<EncodedEvent> {
        let sub = u32::try_from(store_seq).unwrap_or(u32::MAX);
        let encoded = {
            let mut fanout = lock(&self.fanout);
            let id = EventId::new(fanout.producer_last.unwrap_or(0), sub);
            if fanout.history_only.is_some() {
                return fanout.unpublished(id, event, size_hint);
            }
            if fanout.last_id.is_some_and(|last| id <= last) {
                // Out of order: the store numbered it below an event the
                // topic already has (a restart's floor was wrong).
                fanout.turn_history_only(&self.id, &self.tx, HistoryOnlyReason::Gap);
                return fanout.unpublished(id, event, size_hint);
            }
            fanout.push_id(&self.id, &self.config, &self.tx, id, event, size_hint)
        };
        self.published();
        encoded
    }

    /// Number a producer topic entered mid-session (after a restart) from the
    /// durable log: `last_producer_seq` is the latest uploaded event's number
    /// (0: none) and `store_events` the store's event count, which bounds
    /// every hub event's `k`. Returns whether it was set: a topic that has
    /// published, or that the store numbers, is left as it is.
    pub fn sequence_producer_from(
        &self,
        last_producer_seq: EventSeq,
        store_events: EventSeq,
    ) -> bool {
        let mut fanout = lock(&self.fanout);
        if fanout.history_only.is_some()
            || fanout.last_id.is_some()
            || *fanout.numbering.get_or_insert(Numbering::Producer) != Numbering::Producer
        {
            return false;
        }
        let sub = u32::try_from(store_events).unwrap_or(u32::MAX);
        fanout.producer_last = (last_producer_seq > 0).then_some(last_producer_seq);
        fanout.next_seq = last_producer_seq + 1;
        let floor = EventId::new(last_producer_seq, sub);
        fanout.floor = (floor > EventId::default()).then_some(floor);
        true
    }

    /// The producer's numbering restarted (a new recording generation): the
    /// topic serves its followers from history only from now on. Ingest calls
    /// this from its generation-change path.
    pub fn producer_restarted(&self) {
        let mut fanout = lock(&self.fanout);
        if fanout.numbering == Some(Numbering::Producer) {
            fanout.turn_history_only(&self.id, &self.tx, HistoryOnlyReason::ProducerRestarted);
        }
    }

    /// Serve this topic's followers from history only, for good: its
    /// session's events cannot all be numbered like the topic's (a recorded
    /// session's uploads, which the store does not number). Existing
    /// followers are told they lagged and resubscribe into the legacy stream.
    pub fn serve_from_history(&self, reason: HistoryOnlyReason) {
        lock(&self.fanout).turn_history_only(&self.id, &self.tx, reason);
    }

    /// How the topic is numbered (`None`: not yet fixed).
    pub fn numbering(&self) -> Option<Numbering> {
        lock(&self.fanout).numbering
    }

    /// Fix the topic's numbering before its first publish (the store, from
    /// the session row: [`Numbering::Producer`] for a direct session).
    /// Returns the numbering the topic has, which is `numbering` unless an
    /// earlier publish fixed another.
    pub fn fix_numbering(&self, numbering: Numbering) -> Numbering {
        *lock(&self.fanout).numbering.get_or_insert(numbering)
    }

    /// Why the topic serves its followers from history only, if it does.
    pub fn history_only(&self) -> Option<HistoryOnlyReason> {
        lock(&self.fanout).history_only
    }

    /// Record a publish in the metadata (outside the topic's lock).
    fn published(&self) {
        self.meta.send_modify(|current| {
            let meta = Arc::make_mut(current);
            meta.last_event_at = Some(Utc::now());
            meta.events_published += 1;
        });
    }

    /// Subscribe from the cursor `after` (the last id the subscriber holds;
    /// `None`: it holds none). The subscription is registered on the channel
    /// and the ring is read under one lock, so the handover from backlog to
    /// live has no gap and no duplicate. Events older than the ring are named
    /// in [`Subscription::history`].
    pub fn subscribe(&self, after: Option<EventId>) -> Subscription {
        let mut fanout = lock(&self.fanout);
        let rx = self.tx.subscribe();
        let epoch = fanout.epoch;
        if let Some(reason) = fanout.history_only {
            return Subscription {
                history: Some(HistoryGap {
                    after,
                    through: None,
                }),
                backlog: Vec::new(),
                cursor_ahead: false,
                history_only: Some(reason),
                prevented_halts: None,
                rx,
                epoch,
                last: after,
            };
        }
        if fanout.next_seq == SEQ_UNKNOWN && fanout.last_id.is_none() {
            // Nothing published, and the log's length unknown: everything
            // after the cursor is history. The ring is empty, and live events
            // the history read also returns are dropped by id once the
            // subscriber marks what it read.
            return Subscription {
                history: Some(HistoryGap {
                    after,
                    through: None,
                }),
                backlog: Vec::new(),
                cursor_ahead: false,
                history_only: None,
                prevented_halts: None,
                rx,
                epoch,
                last: after,
            };
        }
        // A cursor past the latest published event would otherwise make the
        // subscription drop every live event up to it: clamp it, and say so.
        // The latest id the topic knows exists: its last publish, or (nothing
        // published since it was entered or numbered) the log's last event.
        let latest = fanout.last_id.or(fanout.floor);
        let cursor_ahead = match (after, latest) {
            (Some(after), Some(latest)) => after > latest,
            (Some(_), None) => true,
            (None, _) => false,
        };
        let after = if cursor_ahead { latest } else { after };
        // Events the ring no longer (or never) held, after the cursor.
        let history =
            fanout
                .floor
                .filter(|&floor| after.is_none_or(|after| after < floor))
                .map(|floor| HistoryGap {
                    after,
                    through: Some(floor),
                });
        let backlog: Vec<_> =
            fanout.ring.iter().filter(|e| after.is_none_or(|a| e.id > a)).cloned().collect();
        // Nothing in the ring after the cursor: the subscriber is caught up to
        // the cursor, or (gap) will be to the gap's end once it has read it.
        let last = backlog
            .last()
            .map(|e| e.id)
            .or_else(|| history.and_then(|gap| gap.through))
            .or(after);
        let prevented_halts = fanout.known_halts(&self.id).map(|halts| halts.publication());
        Subscription {
            history,
            backlog,
            cursor_ahead,
            history_only: None,
            prevented_halts,
            rx,
            epoch,
            last,
        }
    }

    /// Seed the topic's prevented-halts level with `halts`, the session's
    /// events before `next_seq` folded ([`TopicPreventedHalts::of_history`]).
    /// The store calls this under the session's append lock, from the events
    /// it holds, before it publishes the event at `next_seq` to a topic that
    /// does not know the level (one entered mid-session: after an eviction,
    /// a restart, or by the roster or a follower before the session's next
    /// event). No follower reads anything for it.
    ///
    /// Returns whether it was taken. A topic that knows its level already,
    /// serves from history only, is producer-numbered (the store does not
    /// hold a direct session's uploads), or whose next event is not
    /// `next_seq` (the fold would not end where the topic does) keeps what
    /// it has.
    pub fn seed_prevented_halts(&self, next_seq: EventSeq, halts: TopicPreventedHalts) -> bool {
        let mut fanout = lock(&self.fanout);
        if fanout.known_halts(&self.id).is_some()
            || fanout.history_only.is_some()
            || fanout.numbering == Some(Numbering::Producer)
            || (fanout.next_seq != SEQ_UNKNOWN && fanout.next_seq != next_seq)
        {
            return false;
        }
        fanout.halts = Some(halts);
        true
    }

    /// Whether the topic knows the session's prevented-halts level.
    pub fn knows_prevented_halts(&self) -> bool {
        lock(&self.fanout).known_halts(&self.id).is_some()
    }

    /// The publication of the session's prevented-halts level, when the
    /// topic knows it and its latest event is `at`: a follower that has
    /// passed `at` and nothing after it publishes this, consistent with what
    /// it was sent. `None` when the topic has published past `at` (the
    /// follower is told the level after a later event), or does not know it.
    pub fn prevented_halts_at(&self, at: Option<EventId>) -> Option<SessionEvent> {
        let mut fanout = lock(&self.fanout);
        if fanout.last_id.or(fanout.floor) != at {
            return None;
        }
        fanout.known_halts(&self.id).map(|halts| halts.publication())
    }

    /// Set the next sequence number of an unsequenced topic (from the
    /// durable log: its stored event count plus one). Returns whether it was
    /// set; a sequenced topic is left as it is. The publish path calls this,
    /// outside every lock but the topic's own, before its first publish.
    pub fn sequence_from(&self, next_seq: EventSeq) -> bool {
        let mut fanout = lock(&self.fanout);
        if fanout.next_seq != SEQ_UNKNOWN {
            return false;
        }
        fanout.next_seq = next_seq.max(1);
        fanout.floor = Fanout::floor_before(fanout.next_seq);
        true
    }

    /// The id of the latest event the topic published or (entered mid-session)
    /// knows the log holds; `None` when it knows of none.
    pub fn last_id(&self) -> Option<EventId> {
        let fanout = lock(&self.fanout);
        fanout.last_id.or(fanout.floor)
    }

    /// Whether the topic knows its next sequence number.
    pub fn is_sequenced(&self) -> bool {
        lock(&self.fanout).next_seq != SEQ_UNKNOWN
    }

    /// The sequence number of the latest published event, if any.
    pub fn last_seq(&self) -> Option<EventSeq> {
        let next = lock(&self.fanout).next_seq;
        (next > 1).then(|| next - 1)
    }

    /// An event reached the session's recording: wake its recording readers.
    pub fn notify_recorded(&self) {
        self.recorded.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// A receiver told each time an event reaches the session's recording.
    pub fn watch_recorded(&self) -> watch::Receiver<u64> {
        self.recorded.subscribe()
    }

    /// Set the session's latest cache-warmth estimate; watchers are told.
    pub fn set_warmth(&self, update: ah_rest_api_contract::SessionCacheWarmthEvent) {
        self.warmth.send_replace(Some(Arc::new(update)));
    }

    /// A receiver told of every later warmth change of this session.
    pub fn watch_warmth(
        &self,
    ) -> watch::Receiver<Option<Arc<ah_rest_api_contract::SessionCacheWarmthEvent>>> {
        self.warmth.subscribe()
    }

    /// The live subscriber count.
    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// The events the broadcast channel holds for its slowest subscriber
    /// (at most [`ActiveSessionConfig::channel_capacity`]).
    #[cfg(test)]
    pub(crate) fn queued_events(&self) -> usize {
        self.tx.len()
    }

    /// The recording byte offset up to which the session's events are
    /// durable.
    pub fn durable_offset(&self) -> u64 {
        self.durable_offset.load(Ordering::Acquire)
    }

    /// Advance the durable offset (never moves it back).
    pub fn advance_durable_offset(&self, offset: u64) {
        self.durable_offset.fetch_max(offset, Ordering::AcqRel);
    }

    /// The topic's recording writer, if one is attached.
    pub fn writer(&self) -> Option<ActiveSessionWriter> {
        lock(&self.writer).clone()
    }

    /// The session's ingest slot: the facts a recording append reads from
    /// memory, owned by ingest ([`crate::ingest_facts`]).
    pub fn ingest(&self) -> &crate::ingest_facts::IngestSlot {
        &self.ingest
    }

    /// The session's launcher on record in `org_id`, when it was read for
    /// that organization ([`Self::remember_launcher`]): `Some(None)` when its
    /// row records none, `None` when not known here.
    pub(crate) fn launcher_in(&self, org_id: &str) -> Option<Option<String>> {
        self.launcher
            .get()
            .filter(|(org, _)| org == org_id)
            .map(|(_, launcher)| launcher.clone())
    }

    /// Keep the launcher the store holds on record for the session in
    /// `org_id` (read from its row, never inferred). The first one kept
    /// stays: the store never changes it.
    pub(crate) fn remember_launcher(&self, org_id: &str, launcher: Option<String>) {
        let _ = self.launcher.set((org_id.to_string(), launcher));
    }

    /// Attach (or with `None`, detach) the recording writer; returns the
    /// previous one, which the caller closes outside any lock.
    pub fn set_writer(&self, writer: Option<ActiveSessionWriter>) -> Option<ActiveSessionWriter> {
        std::mem::replace(&mut *lock(&self.writer), writer)
    }

    fn expired(&self, now: Instant) -> bool {
        self.meta.borrow().ended.is_some_and(|ended| {
            now.saturating_duration_since(ended) >= self.config.linger_after_end
        })
    }
}

/// The sharded map of active-session topics. Lookups and inserts lock one
/// shard briefly; nothing holds a shard across `.await` or I/O.
#[derive(Debug, Default)]
pub struct ActiveSessions {
    topics: DashMap<Arc<str>, Arc<ActiveSession>>,
    config: ActiveSessionConfig,
    /// The roster's own state (HHP-M3, [`crate::roster`]): whether its
    /// startup seed completed.
    pub roster: crate::roster::RosterState,
    /// Bumped whenever a topic is entered ([`Self::get_or_enter`] creates
    /// one): a reader waiting for a session's topic to exist wakes on it
    /// instead of polling (HHP-M6, a watch card opened before its session
    /// has a topic).
    entered: tokio::sync::watch::Sender<u64>,
    /// The newest listable recordings and their summaries (production 0.6.18
    /// HF7, [`crate::recent_recordings`]), kept current by the summary
    /// maintainer through [`crate::roster::recording_folded`].
    pub recent_recordings: crate::recent_recordings::RecentRecordings,
}

impl ActiveSessions {
    pub fn new(config: ActiveSessionConfig) -> Self {
        Self {
            topics: DashMap::new(),
            config,
            roster: Default::default(),
            entered: Default::default(),
            recent_recordings: Default::default(),
        }
    }

    pub fn config(&self) -> ActiveSessionConfig {
        self.config
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<ActiveSession>> {
        self.topics.get(session_id).map(|entry| Arc::clone(entry.value()))
    }

    /// The topic of `session_id`, entering it with `init` (the session's
    /// metadata and its next sequence number) when absent. `init` runs at
    /// most once per entry, under the shard's lock, so it must not block.
    pub fn get_or_enter(
        &self,
        session_id: &str,
        init: impl FnOnce() -> (ActiveSessionMeta, EventSeq),
    ) -> Arc<ActiveSession> {
        if let Some(topic) = self.get(session_id) {
            return topic;
        }
        let mut created = false;
        let entry = self.topics.entry(Arc::from(session_id)).or_insert_with(|| {
            created = true;
            let (meta, next_seq) = init();
            Arc::new(ActiveSession::new(meta, next_seq, self.config))
        });
        let topic = Arc::clone(entry.value());
        drop(entry);
        if created {
            self.entered.send_modify(|count| *count = count.wrapping_add(1));
        }
        topic
    }

    /// A receiver told each time a topic is entered (any session's).
    pub fn watch_entered(&self) -> tokio::sync::watch::Receiver<u64> {
        self.entered.subscribe()
    }

    /// Remove a topic now (the session was deleted). Its subscribers see the
    /// channel close once they drain it.
    pub fn remove(&self, session_id: &str) -> Option<Arc<ActiveSession>> {
        self.topics.remove(session_id).map(|(_, topic)| topic)
    }

    pub fn len(&self) -> usize {
        self.topics.len()
    }

    pub fn is_empty(&self) -> bool {
        self.topics.is_empty()
    }

    /// Every topic, as `Arc`s (the roster). Locks one shard at a time.
    pub fn snapshot(&self) -> Vec<Arc<ActiveSession>> {
        self.topics.iter().map(|entry| Arc::clone(entry.value())).collect()
    }

    /// Evict the topics whose session ended at least
    /// [`ActiveSessionConfig::linger_after_end`] before `now`. Returns how
    /// many were evicted.
    /// Sweep ended topics every `every` (HHP-M4 F5), timed as the
    /// `topic_eviction` job. The task holds the map weakly and stops once
    /// the map is gone; the caller keeps its handle to abort it at shutdown.
    pub fn spawn_eviction(self: &Arc<Self>, every: Duration) -> tokio::task::JoinHandle<()> {
        let topics = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(every);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(topics) = topics.upgrade() else {
                    return;
                };
                let started = Instant::now();
                let evicted = topics.evict_ended(Instant::now());
                ah_hub_metrics::record_job(
                    ah_hub_metrics::Job::TopicEviction,
                    ah_hub_metrics::Outcome::Ok,
                    started.elapsed(),
                    Duration::ZERO,
                );
                if evicted > 0 {
                    tracing::debug!(
                        evicted,
                        remaining = topics.len(),
                        "evicted ended active-session topics"
                    );
                }
            }
        })
    }

    /// Route every cache-warmth update of `updates` (the tracker's one
    /// channel) to its session's topic, if the session has one (HHP-M4 F7).
    /// A lagged router skips what it missed: the next update of a session
    /// carries its whole estimate.
    pub fn spawn_warmth_router(
        self: &Arc<Self>,
        mut updates: broadcast::Receiver<ah_rest_api_contract::SessionCacheWarmthEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let topics = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                match updates.recv().await {
                    Ok(update) => {
                        let Some(topics) = topics.upgrade() else {
                            return;
                        };
                        if let Some(topic) = topics.get(&update.session_id) {
                            topic.set_warmth(update);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        })
    }

    pub fn evict_ended(&self, now: Instant) -> usize {
        // Dropped here, after every shard lock is released.
        self.take_ended(now).len()
    }

    /// Remove the topics that have lingered past their end and hand them to
    /// the caller. The map holds no shard lock while a topic is freed: the
    /// last reference to its ring (up to [`ActiveSessionConfig::ring_max_bytes`])
    /// is dropped by the caller, not inside `retain`, where a lookup of any
    /// session on the same shard would wait behind the free (HHP-M4 2c.1).
    /// Each removal re-checks the topic under its shard's lock, so a topic
    /// whose session resumed after the scan stays.
    pub(crate) fn take_ended(&self, now: Instant) -> Vec<Arc<ActiveSession>> {
        let ended: Vec<Arc<str>> = self
            .topics
            .iter()
            .filter(|entry| entry.value().expired(now))
            .map(|entry| Arc::clone(entry.key()))
            .collect();
        ended
            .iter()
            .filter_map(|id| {
                self.topics.remove_if(id, |_, topic| topic.expired(now)).map(|(_, topic)| topic)
            })
            .collect()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under one of these short sections leaves consistent state.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "active_session_tests.rs"]
pub(crate) mod tests;
