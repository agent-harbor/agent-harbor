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
//!   durable event (owned by ingest, HHP-M5).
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
//! | Publishing events            | the store's one append path (HHP-M4), which ingest calls | [`ActiveSession::publish_as`] with the store's per-session sequence number (it sequences an unsequenced topic; a disagreement renumbers it and is an error), or [`ActiveSession::sequence_from`] once then [`ActiveSession::publish`]; one publisher order per session (the store's per-session append lock), nothing else publishes |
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
//!   or from history.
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

use ah_rest_api_contract::SessionEvent;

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

/// Events dropped from a lagging subscriber's channel, over the process'
/// life (HHP-M4 F6: slow consumers are counted, never silently dropped).
static LAGGED_SUBSCRIPTIONS: AtomicU64 = AtomicU64::new(0);
/// Frames encoded by [`EncodedEvent::frame`], over the process' life (the
/// encode-once check of HHP-M4).
static FRAME_ENCODINGS: AtomicU64 = AtomicU64::new(0);

/// Topics renumbered by [`ActiveSession::publish_as`] because the store's
/// sequence number disagreed with the topic's, over the process' life.
static TOPIC_RENUMBERS: AtomicU64 = AtomicU64::new(0);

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
    seq: EventSeq,
    /// The topic's numbering this `seq` belongs to ([`Fanout::epoch`]).
    epoch: u64,
    event: SessionEvent,
    size_hint: usize,
    /// The encoded SSE `data` payload per redaction policy; a handful of
    /// policies at most, so a short list.
    frames: Mutex<Vec<(RedactionPolicy, Bytes)>>,
}

impl EncodedEvent {
    fn new(seq: EventSeq, epoch: u64, event: SessionEvent, size_hint: usize) -> Self {
        Self {
            seq,
            epoch,
            event,
            size_hint,
            frames: Mutex::new(Vec::new()),
        }
    }

    pub fn seq(&self) -> EventSeq {
        self.seq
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
    Lagged { after: Option<EventSeq> },
}

/// Events a new subscription must read from history before its backlog:
/// those with `after < seq < before` (`after = None`: from the session's
/// first event; `before = None`: open-ended, every event the log holds,
/// which is what an unsequenced topic answers). Empty ranges are never
/// returned. After reading it, the subscriber calls
/// [`Subscription::mark_delivered`] with the last sequence number it read,
/// so live events the read already covered are dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryGap {
    pub after: Option<EventSeq>,
    pub before: Option<EventSeq>,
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
    rx: broadcast::Receiver<Arc<EncodedEvent>>,
    /// The topic's numbering when the subscription was taken: an event of
    /// another ([`ActiveSession::publish_as`] renumbered the topic) is
    /// reported as [`Delivery::Lagged`], since its `seq` is not comparable.
    epoch: u64,
    /// The last sequence number handed to the subscriber (from the backlog,
    /// or the cursor it named); later deliveries at or below it are dropped.
    last: Option<EventSeq>,
}

impl Subscription {
    /// The next live delivery; `None` when the topic is gone.
    pub async fn recv(&mut self) -> Option<Delivery> {
        loop {
            match self.rx.recv().await {
                Ok(event) => {
                    if event.epoch != self.epoch {
                        // Renumbered: the cursor means nothing on this
                        // channel any more. Later events of the new
                        // numbering are compared with each other.
                        self.epoch = event.epoch;
                        LAGGED_SUBSCRIPTIONS.fetch_add(1, Ordering::Relaxed);
                        return Some(Delivery::Lagged { after: self.last });
                    }
                    if self.last.is_some_and(|last| event.seq <= last) {
                        continue;
                    }
                    self.last = Some(event.seq);
                    return Some(Delivery::Event(event));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    LAGGED_SUBSCRIPTIONS.fetch_add(1, Ordering::Relaxed);
                    tracing::info!(
                        skipped,
                        after = self.last,
                        "active session subscriber lagged; it resumes from the ring or history"
                    );
                    return Some(Delivery::Lagged { after: self.last });
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// The last sequence number delivered (or named as the cursor).
    pub fn last_seq(&self) -> Option<EventSeq> {
        self.last
    }

    /// Record that the subscriber has had every event up to `seq` (from a
    /// history read), so live deliveries at or below it are dropped.
    pub fn mark_delivered(&mut self, seq: EventSeq) {
        self.last = Some(self.last.map_or(seq, |last| last.max(seq)));
    }
}

struct Fanout {
    /// The sequence number the next published event gets;
    /// [`SEQ_UNKNOWN`] while the topic is unsequenced.
    next_seq: EventSeq,
    /// Bumped each time [`ActiveSession::publish_as`] renumbers the topic.
    epoch: u64,
    ring: VecDeque<Arc<EncodedEvent>>,
    ring_bytes: usize,
}

impl Fanout {
    /// Number `event` with `next_seq`, push it to the ring within its bounds
    /// and broadcast it. Called with the topic's lock held, so a concurrent
    /// `subscribe` sees the event either in its ring snapshot or on its
    /// channel, never both and never neither.
    fn push(
        &mut self,
        config: &ActiveSessionConfig,
        tx: &broadcast::Sender<Arc<EncodedEvent>>,
        event: SessionEvent,
        size_hint: usize,
    ) -> Arc<EncodedEvent> {
        let encoded = Arc::new(EncodedEvent::new(
            self.next_seq,
            self.epoch,
            event,
            size_hint,
        ));
        self.next_seq += 1;
        self.ring_bytes += size_hint;
        self.ring.push_back(Arc::clone(&encoded));
        while self.ring.len() > 1
            && (self.ring.len() > config.ring_max_events || self.ring_bytes > config.ring_max_bytes)
        {
            if let Some(old) = self.ring.pop_front() {
                self.ring_bytes -= old.size_hint;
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
    /// What a recording append needs to know about the session (HHP-M5,
    /// owned by ingest: [`crate::ingest_facts`]).
    ingest: crate::ingest_facts::IngestSlot,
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
                ring: VecDeque::new(),
                ring_bytes: 0,
            }),
            tx,
            durable_offset: AtomicU64::new(0),
            writer: Mutex::new(None),
            ingest: crate::ingest_facts::IngestSlot::default(),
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
            fanout.push(&self.config, &self.tx, event, size_hint)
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
            if fanout.next_seq == SEQ_UNKNOWN {
                fanout.next_seq = seq;
            } else if let Some(published) = fanout
                .ring
                .iter()
                .rev()
                .find(|e| e.seq == seq)
                .filter(|e| e.event == event)
                .map(Arc::clone)
            {
                // A retried publish of an event the topic already has (a
                // delivery projection re-run after a later step failed).
                return published;
            } else if fanout.next_seq != seq {
                TOPIC_RENUMBERS.fetch_add(1, Ordering::Relaxed);
                tracing::error!(
                    session_id = %self.id,
                    topic_next_seq = fanout.next_seq,
                    store_seq = seq,
                    "active session numbering disagreed with the store's; renumbered"
                );
                fanout.next_seq = seq;
                fanout.epoch += 1;
                fanout.ring.clear();
                fanout.ring_bytes = 0;
            }
            fanout.push(&self.config, &self.tx, event, size_hint)
        };
        self.published();
        encoded
    }

    /// Record a publish in the metadata (outside the topic's lock).
    fn published(&self) {
        self.meta.send_modify(|current| {
            let meta = Arc::make_mut(current);
            meta.last_event_at = Some(Utc::now());
            meta.events_published += 1;
        });
    }

    /// Subscribe from the cursor `after` (the last sequence number the
    /// subscriber holds; `None`: it holds none). The subscription is
    /// registered on the channel and the ring is read under one lock, so the
    /// handover from backlog to live has no gap and no duplicate. Events
    /// older than the ring are named in [`Subscription::history`].
    pub fn subscribe(&self, after: Option<EventSeq>) -> Subscription {
        let fanout = lock(&self.fanout);
        let rx = self.tx.subscribe();
        if fanout.next_seq == SEQ_UNKNOWN {
            // Nothing published, and the log's length unknown: everything
            // after the cursor is history. The ring is empty, and live events
            // the history read also returns are dropped by sequence number
            // once the subscriber marks what it read.
            return Subscription {
                history: Some(HistoryGap {
                    after,
                    before: None,
                }),
                backlog: Vec::new(),
                cursor_ahead: false,
                rx,
                epoch: fanout.epoch,
                last: after,
            };
        }
        // A cursor past the latest published event would otherwise make the
        // subscription drop every live event up to it: clamp it, and say so.
        let latest = fanout.next_seq - 1;
        let cursor_ahead = after.is_some_and(|a| a > latest);
        let after = if cursor_ahead {
            Some(latest).filter(|&s| s > 0)
        } else {
            after
        };
        // The oldest sequence number still in memory: the ring's first, or
        // (empty ring) the next one to be published.
        let oldest_in_memory = fanout.ring.front().map_or(fanout.next_seq, |e| e.seq);
        let wants_from = after.map_or(1, |a| a + 1);
        let history = (wants_from < oldest_in_memory).then_some(HistoryGap {
            after,
            before: Some(oldest_in_memory),
        });
        let backlog: Vec<_> = fanout
            .ring
            .iter()
            .filter(|e| after.is_none_or(|a| e.seq > a))
            .cloned()
            .collect();
        let last = backlog.last().map(|e| e.seq).or_else(|| {
            // Nothing in the ring after the cursor: the subscriber is caught up
            // to the cursor, or (gap) will be after reading history.
            match history {
                Some(gap) => gap.before.map(|b| b - 1).filter(|&s| s > 0),
                None => after,
            }
        });
        Subscription {
            history,
            backlog,
            cursor_ahead,
            rx,
            epoch: fanout.epoch,
            last,
        }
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
        true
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

    /// The live subscriber count.
    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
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
}

impl ActiveSessions {
    pub fn new(config: ActiveSessionConfig) -> Self {
        Self {
            topics: DashMap::new(),
            config,
            roster: Default::default(),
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
        let entry = self.topics.entry(Arc::from(session_id)).or_insert_with(|| {
            let (meta, next_seq) = init();
            Arc::new(ActiveSession::new(meta, next_seq, self.config))
        });
        Arc::clone(entry.value())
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
    pub fn evict_ended(&self, now: Instant) -> usize {
        let before = self.topics.len();
        self.topics.retain(|_, topic| !topic.expired(now));
        before.saturating_sub(self.topics.len())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under one of these short sections leaves consistent state.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "active_session_tests.rs"]
mod tests;
