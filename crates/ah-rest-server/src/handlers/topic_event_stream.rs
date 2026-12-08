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
    /// The latest id the source holds as far as it was read (a producer
    /// stream's, or the whole history's last), passed over or kept; `None`
    /// when the source does not say. Tells a cursor past everything the
    /// session holds (hff26).
    pub source_last: Option<EventId>,
    /// The gap cannot be numbered like the topic (uploads the store did not
    /// number): the topic turns history-only. A read that fails is `None`
    /// instead, and ends only the stream that read it.
    pub unnumbered: bool,
    /// Nothing was read: the read needs a hold, none is free, and the stream
    /// is not answered yet ([`HeldCatchUp::take_or_defer`]). It is read again
    /// from the answered stream, which then waits for a hold.
    pub pending: bool,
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
    page.source_last = history.last().map(|(id, _)| *id);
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

/// How many event-stream catch-ups may hold a gap's history at once
/// (0.6.18 HF-catch-up-bound): a store gap read whole, or a direct session's
/// stored rows and their mirror keys ([`ProducerStream`]). A catch-up holds
/// its history for as long as its follower drains it (minutes for a large
/// session), so after a restart a wave of reconnecting streams held one each
/// at once (production 2026-12-06: ~65, up to 95,108 events and 658 s each,
/// the hub's memory +1 GB a minute). The others wait for a permit.
pub(crate) const HELD_CATCH_UPS: usize = 8;

static HELD_CATCH_UP_PERMITS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(HELD_CATCH_UPS)));

/// Catch-ups holding a history now ([`HeldCatchUp`]).
static HELD_CATCH_UPS_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Tests only: the most catch-ups that held a history at once.
#[cfg(test)]
pub(crate) static MOST_HELD_CATCH_UPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

tokio::task_local! {
    /// Set while a stream reads its first page before it is answered
    /// ([`catch_up`]): a read that needs a hold then defers instead of waiting.
    static MAY_DEFER: bool;
}

/// A hold taken, or deferred until the stream is answered
/// ([`HeldCatchUp::take_or_defer`]).
pub(crate) enum Hold {
    Held(HeldCatchUp),
    Deferred,
}

impl HistoryPage {
    /// Nothing read: the read waits for a hold once the stream is answered.
    pub(crate) fn deferred() -> Self {
        Self {
            more: true,
            pending: true,
            ..Self::default()
        }
    }
}

/// Catch-ups waiting for a hold now (HF-catch-up-queue,
/// `ah_hub_event_stream_catch_up_waiters`).
static CATCH_UP_WAITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Tests only: the catch-ups waiting for a hold now.
#[cfg(test)]
pub(crate) fn catch_up_waiters() -> usize {
    CATCH_UP_WAITERS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Tests only: every hold released, as (reason, pages, events).
#[cfg(test)]
pub(crate) static RELEASED_CATCH_UPS: std::sync::LazyLock<
    std::sync::Mutex<Vec<(&'static str, u64, u64)>>,
> = std::sync::LazyLock::new(Default::default);

/// A catch-up waiting for its hold ([`HeldCatchUp::take`]): counted in
/// `ah_hub_event_stream_catch_up_waiters` while it waits; a wait dropped
/// before its permit (the client went away) is observed as `gone`.
struct WaitingCatchUp {
    started: std::time::Instant,
    taken: bool,
}

impl WaitingCatchUp {
    fn start() -> Self {
        let now = CATCH_UP_WAITERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        ah_hub_metrics::hub().event_stream_catch_up_waiters.with(&[]).set(now as f64);
        Self {
            started: std::time::Instant::now(),
            taken: false,
        }
    }
}

/// One waiter fewer, never below zero; the waiters now.
fn leave_queue() -> usize {
    let previous = CATCH_UP_WAITERS
        .fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |waiters| Some(waiters.saturating_sub(1)),
        )
        .unwrap_or_default();
    previous.saturating_sub(1)
}

impl Drop for WaitingCatchUp {
    fn drop(&mut self) {
        let now = leave_queue();
        let metrics = ah_hub_metrics::hub();
        metrics.event_stream_catch_up_waiters.with(&[]).set(now as f64);
        let outcome = if self.taken { "taken" } else { "gone" };
        metrics
            .event_stream_catch_up_wait_seconds
            .with(&[outcome])
            .observe(self.started.elapsed().as_secs_f64());
    }
}

/// A catch-up's hold on one of [`HELD_CATCH_UPS`]: taken before its history
/// is read and kept with it ([`GapPaging`]) until the gap is passed or the
/// follower is gone, released when dropped. Its release is observed
/// (`ah_hub_event_stream_catch_up_held_seconds{reason}`) and logged once, with
/// the pages and events it served (HF-catch-up-queue).
pub(crate) struct HeldCatchUp {
    _permit: tokio::sync::OwnedSemaphorePermit,
    session_id: String,
    taken_at: std::time::Instant,
    waited: std::time::Duration,
    pages: u64,
    events: u64,
    /// Why it is released: `done` (the gap's last page read), `error` (a read
    /// failed), else `disconnect` (the stream was dropped while holding it).
    reason: &'static str,
}

impl HeldCatchUp {
    /// Wait for a permit. `None` only if the semaphore were closed, which it
    /// never is.
    pub(crate) async fn take(session_id: &str) -> Option<Self> {
        let mut waiting = WaitingCatchUp::start();
        let permit = Arc::clone(&HELD_CATCH_UP_PERMITS).acquire_owned().await.ok()?;
        waiting.taken = true;
        let waited = waiting.started.elapsed();
        drop(waiting);
        let now = HELD_CATCH_UPS_NOW.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        #[cfg(test)]
        MOST_HELD_CATCH_UPS.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
        ah_hub_metrics::hub().event_stream_held_catch_ups.with(&[]).set(now as f64);
        Some(Self {
            _permit: permit,
            session_id: session_id.to_string(),
            taken_at: std::time::Instant::now(),
            waited,
            pages: 0,
            events: 0,
            reason: "disconnect",
        })
    }

    /// [`Self::take`], except that a read made before its stream is answered
    /// ([`MAY_DEFER`]) does not wait when no permit is free: it defers, and
    /// the answered stream asks again (and waits) (HF-catch-up-queue).
    pub(crate) async fn take_or_defer(session_id: &str) -> Option<Hold> {
        if !MAY_DEFER.try_with(|may| *may).unwrap_or(false) {
            return Self::take(session_id).await.map(Hold::Held);
        }
        match Arc::clone(&HELD_CATCH_UP_PERMITS).try_acquire_owned() {
            Ok(permit) => {
                let now = HELD_CATCH_UPS_NOW.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                #[cfg(test)]
                MOST_HELD_CATCH_UPS.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                ah_hub_metrics::hub().event_stream_held_catch_ups.with(&[]).set(now as f64);
                Some(Hold::Held(Self {
                    _permit: permit,
                    session_id: session_id.to_string(),
                    taken_at: std::time::Instant::now(),
                    waited: std::time::Duration::ZERO,
                    pages: 0,
                    events: 0,
                    reason: "disconnect",
                }))
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => Some(Hold::Deferred),
            Err(tokio::sync::TryAcquireError::Closed) => None,
        }
    }

    /// Count a page served under this hold.
    fn served(&mut self, events: usize) {
        self.pages += 1;
        self.events += u64::try_from(events).unwrap_or(u64::MAX);
    }
}

impl Drop for HeldCatchUp {
    fn drop(&mut self) {
        let now = HELD_CATCH_UPS_NOW.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) - 1;
        let metrics = ah_hub_metrics::hub();
        metrics.event_stream_held_catch_ups.with(&[]).set(now as f64);
        let held = self.taken_at.elapsed();
        metrics
            .event_stream_catch_up_held_seconds
            .with(&[self.reason])
            .observe(held.as_secs_f64());
        tracing::info!(
            target: ah_hub_metrics::PERF_TARGET,
            event = "catch_up_released",
            session_id = %self.session_id,
            held_ms = u64::try_from(held.as_millis()).unwrap_or(u64::MAX),
            waited_ms = u64::try_from(self.waited.as_millis()).unwrap_or(u64::MAX),
            pages = self.pages,
            events = self.events,
            reason = self.reason,
            "an event stream's catch-up released its hold"
        );
        #[cfg(test)]
        RELEASED_CATCH_UPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((self.reason, self.pages, self.events));
    }
}

/// The key a direct session's stored event is recognised by in its recording
/// (its mirror there, [`assemble_producer_history`]): a 64-bit hash of its
/// encoding, 8 bytes per stored row where the key was the encoding itself
/// (0.6.18 HF-catch-up-bound). Two different events share a key with
/// probability about rows^2 / 2^64.
pub(crate) fn mirror_key(event: &SessionEvent) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    serde_json::to_vec(event).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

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
                // HF-sse-producer: a producer-numbered gap is streamed a block
                // at a time, never read whole.
                if held.is_none() && numbering == Numbering::Producer {
                    let mut hold = match HeldCatchUp::take_or_defer(&session_id).await? {
                        Hold::Held(hold) => hold,
                        Hold::Deferred => return Some(HistoryPage::deferred()),
                    };
                    // HF-gap-read-from-offset: from the look-back before the
                    // gap's cursor, not from the session's start.
                    let Some(stream) = ProducerStream::open(
                        &state,
                        &session_id,
                        range.after,
                        gap_lookback(&session_id),
                        gap_read_from_offset_enabled(&session_id),
                    )
                    .await
                    else {
                        hold.reason = "error";
                        return None;
                    };
                    *held = Some(GapPaging::Producer {
                        stream: Some(Box::new(stream)),
                        hold,
                    });
                }
                if let Some(GapPaging::Producer { stream, hold }) = held.as_mut() {
                    let taken = stream.take()?;
                    let started = std::time::Instant::now();
                    let Some((mut taken, page)) = on_blocking_pool(async move {
                        let mut taken = taken;
                        let page = taken.page(range);
                        (taken, page)
                    })
                    .await
                    else {
                        // The read failed: release the hold now, as an error.
                        hold.reason = "error";
                        *held = None;
                        return None;
                    };
                    taken.elapsed += started.elapsed();
                    // HF-gap-read-from-offset: a read from the look-back that
                    // cannot prove the rest equal to a read from zero stops;
                    // the gap is read from zero, after what was passed.
                    let (taken, page) = match taken.fallback() {
                        None => (taken, page),
                        Some((reason, skew)) => {
                            if reason == FromZeroReason::LookbackExceeded {
                                warn_lookback_exceeded(
                                    &session_id,
                                    skew,
                                    gap_lookback(&session_id),
                                    taken.first_after,
                                );
                            }
                            let Some(fresh) =
                                ProducerStream::reopen_from_zero(&state, &session_id, reason).await
                            else {
                                hold.reason = "error";
                                *held = None;
                                return None;
                            };
                            let Some(continued) = on_blocking_pool(async move {
                                continue_from_zero(&taken, fresh, range, page)
                            })
                            .await
                            else {
                                hold.reason = "error";
                                *held = None;
                                return None;
                            };
                            let (continued, page) = continued;
                            (Box::new(continued), page)
                        }
                    };
                    hold.served(page.events.len());
                    if page.more {
                        *stream = Some(taken);
                    } else {
                        hold.reason = "done";
                        if let Some(outcome) = taken.shadow_outcome() {
                            ah_hub_metrics::hub().gap_read_shadow_total.with(&[outcome]).inc();
                        }
                        note_large_history(
                            &session_id,
                            "topic_history_stream",
                            numbering,
                            range.after.is_some() || taken.first_after.is_some(),
                            taken.streamed,
                            std::time::Instant::now() - taken.elapsed,
                        );
                        if taken.out_of_order > 0 {
                            // HF-gap-read-from-offset: a read from the look-back
                            // assumes the producer's order; reads from zero
                            // measure how often it does not hold.
                            if matches!(taken.mode, GapReadMode::FromZero(_)) {
                                ah_hub_metrics::hub()
                                    .gap_read_out_of_order_total
                                    .with(&[])
                                    .add(u64::try_from(taken.out_of_order).unwrap_or(u64::MAX));
                            }
                            // The merge's documented limit, seen in production.
                            tracing::warn!(
                                target: ah_hub_metrics::PERF_TARGET,
                                session_id,
                                out_of_order = taken.out_of_order,
                                streamed = taken.streamed,
                                "a direct session's recording held events below one read \
                                 before them; the streamed history passed them where they \
                                 came (HF-sse-producer)"
                            );
                        }
                        *held = None;
                    }
                    return Some(page);
                }
                if held.is_none() {
                    let source = match numbering {
                        Numbering::Store => resume_source(
                            store_gap_source(&state, &session_id, range.high_water).await,
                            range.after,
                            state.session_store.pages_store_events(),
                        ),
                        Numbering::Producer => GapSource::Whole,
                    };
                    *held = Some(match source {
                        GapSource::Ranged => GapPaging::Ranged,
                        GapSource::Unnumbered => {
                            return Some(HistoryPage {
                                unnumbered: true,
                                ..HistoryPage::default()
                            });
                        }
                        GapSource::Whole => {
                            let mut hold = match HeldCatchUp::take_or_defer(&session_id).await? {
                                Hold::Held(hold) => hold,
                                Hold::Deferred => return Some(HistoryPage::deferred()),
                            };
                            let Some(history) = whole_history_off_worker(
                                &state,
                                &session_id,
                                numbering,
                                range.after.is_some(),
                            )
                            .await
                            else {
                                hold.reason = "error";
                                return None;
                            };
                            GapPaging::Whole {
                                history: Arc::new(history),
                                hold,
                            }
                        }
                    });
                }
                let ranged = matches!(held.as_ref(), Some(GapPaging::Ranged));
                let page = if ranged {
                    match ranged_page(&state, &session_id, range).await {
                        Some(page) => page,
                        // The key read failed: read the gap whole instead.
                        None => {
                            let mut hold = match HeldCatchUp::take_or_defer(&session_id).await? {
                                Hold::Held(hold) => hold,
                                Hold::Deferred => return Some(HistoryPage::deferred()),
                            };
                            let Some(whole) = whole_history_off_worker(
                                &state,
                                &session_id,
                                numbering,
                                range.after.is_some(),
                            )
                            .await
                            else {
                                hold.reason = "error";
                                return None;
                            };
                            let whole = Arc::new(whole);
                            let page = page_of(&whole, range);
                            *held = Some(GapPaging::Whole {
                                history: whole,
                                hold,
                            });
                            page
                        }
                    }
                } else {
                    match held.as_ref() {
                        Some(GapPaging::Whole { history, .. }) => page_of(history, range),
                        _ => HistoryPage::default(),
                    }
                };
                if let Some(GapPaging::Whole { hold, .. }) = held.as_mut() {
                    hold.served(page.events.len());
                    if !page.more {
                        hold.reason = "done";
                    }
                }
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
    /// From the whole history, read once for the gap, held under its
    /// [`HeldCatchUp`].
    Whole {
        history: NumberedHistory,
        hold: HeldCatchUp,
    },
    /// A producer-numbered session's history, streamed (HF-sse-producer);
    /// `None` only while a page is being read. Its stored rows are held under
    /// its [`HeldCatchUp`].
    Producer {
        stream: Option<Box<ProducerStream>>,
        hold: HeldCatchUp,
    },
}

/// The most events a [`ProducerStream`] held at once (tests: its bound).
#[cfg(test)]
pub(crate) static MOST_STREAM_BUFFERED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// A producer-numbered (direct) session's history streamed in id order
/// (production hotfix HF-sse-producer, 0.6.18): the same events with the same
/// ids, in the same order, as [`assemble_producer_history`] over the whole
/// history, while holding only the hub's own stored rows, one block of the
/// recording and one page. Production, Build C: such histories of 1.6-4.3 M
/// events were read whole (up to 153 s and gigabytes each) on every lag of
/// their followers.
///
/// The merge relies on the recording's uploads coming in `event_idx` order (a
/// producer's sequence is gapless and rising). A recorded event that is not
/// (an unmatched mirror of the hub's own event, numbered by the hub's count)
/// is counted in `out_of_order` and passed where it comes, which a follower
/// past its id would not get; the whole read placed it by its id.
pub(crate) struct ProducerStream {
    rows: VecDeque<(EventId, SessionEvent)>,
    /// The anchors of the kept rows not yet paired with a mirror, by mirror
    /// key, lowest first: a key's count is its anchors' number.
    mirrored: std::collections::HashMap<u64, VecDeque<u64>>,
    /// The mirror keys of the rows anchored before the look-back, taken to
    /// be mirrored before it already (HF-gap-read-from-offset): keys only,
    /// never events.
    settled: HashSet<u64>,
    blocks: Option<crate::ahr_events::IndexedEventBlocks>,
    recorded: VecDeque<(EventId, SessionEvent)>,
    last_recorded: Option<EventId>,
    last_out: Option<EventId>,
    ahead: Option<(EventId, SessionEvent)>,
    /// The largest producer number read so far (a mirror's position).
    position: u64,
    /// The look-back's first producer number (`c - W`; 0 from zero).
    lookback_start: u64,
    /// The cursor of a read from the look-back.
    cursor: Option<EventId>,
    /// A read from zero with reads from the look-back off: the cursor and
    /// look-back a read from the look-back would have had, and what it
    /// would have done ([`Self::shadow_outcome`]).
    shadow: Option<(EventId, u64)>,
    shadowed: Option<FromZeroReason>,
    /// The read cannot prove the rest equal to a read from zero and stops,
    /// for a read from zero to take over ([`Self::fallback`]): why, and the
    /// skew's lower bound for `lookback_exceeded`.
    stopped: Option<(FromZeroReason, u64)>,
    /// How this stream reads its history.
    pub(crate) mode: GapReadMode,
    /// The last id passed into a page.
    last_passed: Option<EventId>,
    /// Events passed into pages so far.
    pub(crate) streamed: usize,
    /// Time spent reading, over the pages.
    pub(crate) elapsed: std::time::Duration,
    /// The cursor of the gap's first page.
    pub(crate) first_after: Option<EventId>,
    /// Recorded events below one read before them (see above).
    pub(crate) out_of_order: usize,
}

/// The look-back of a direct session's catch-up from a cursor `c`, in
/// producer sequence numbers: rows anchored at `c - W` or later are kept and
/// the recording is read from the block that can hold `c - W`
/// (HF-gap-read-from-offset). The cap; to be tuned from
/// `ah_hub_gap_read_mirror_skew`.
pub(crate) const GAP_LOOKBACK: u64 = 65_536;

/// The look-back of `session_id`'s catch-ups: [`GAP_LOOKBACK`], or in tests
/// the one [`GAP_LOOKBACK_FOR`] sets for it.
fn gap_lookback(session_id: &str) -> u64 {
    #[cfg(test)]
    if let Some(lookback) = GAP_LOOKBACK_FOR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
    {
        return *lookback;
    }
    #[cfg(not(test))]
    let _ = session_id;
    GAP_LOOKBACK
}

/// Whether `session_id`'s catch-ups read from the look-back: only where
/// `AH_HUB_GAP_READ_FROM_OFFSET=1` (off by default, HF-gap-read-from-offset:
/// enabled after `ah_hub_gap_read_out_of_order_total` stays at zero on
/// production for 48 hours; the hub's NixOS module sets it from
/// `services.agent-harbor.fleet-hub.gapReadFromOffset`); in tests, for a
/// session given a look-back in
/// [`GAP_LOOKBACK_FOR`].
fn gap_read_from_offset_enabled(session_id: &str) -> bool {
    #[cfg(test)]
    if GAP_LOOKBACK_FOR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(session_id)
    {
        return true;
    }
    #[cfg(not(test))]
    let _ = session_id;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("AH_HUB_GAP_READ_FROM_OFFSET").is_ok_and(|value| value == "1")
    })
}

/// Tests: a session's look-back, in place of [`GAP_LOOKBACK`].
#[cfg(test)]
pub(crate) static GAP_LOOKBACK_FOR: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(Default::default);

/// How a direct session's catch-up reads its history
/// (`ah_hub_history_loads_total{caller="topic_history_stream", mode, reason}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GapReadMode {
    /// From the look-back before the cursor.
    FromOffset,
    /// From the recording's first block, and why.
    FromZero(FromZeroReason),
}

/// Why a direct session's catch-up reads from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FromZeroReason {
    /// The follower named no id.
    NoCursor,
    /// The id is within the look-back of the start (`c <= W`).
    CursorBeforeLookback,
    /// The recording's block headers could not be read.
    NoIndex,
    /// A recorded event matched a row anchored before the look-back.
    LookbackExceeded,
    /// The search's probes did not rise in the producer's order.
    NonMonotonic,
    /// A kept row's mirror was paired at an id past the cursor: an upload
    /// before the look-back, not read, may have taken that row's count, and
    /// a read from zero would then send the mirror.
    AmbiguousMirror,
    /// Reads from the look-back are off (`AH_HUB_GAP_READ_FROM_OFFSET`).
    Disabled,
}

impl GapReadMode {
    /// The mode's `(mode, reason)` labels.
    pub(crate) fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::FromOffset => ("from_offset", ""),
            Self::FromZero(reason) => (
                "from_zero",
                match reason {
                    FromZeroReason::NoCursor => "no_cursor",
                    FromZeroReason::CursorBeforeLookback => "cursor_before_lookback",
                    FromZeroReason::NoIndex => "no_index",
                    FromZeroReason::LookbackExceeded => "lookback_exceeded",
                    FromZeroReason::NonMonotonic => "non_monotonic",
                    FromZeroReason::AmbiguousMirror => "ambiguous_mirror",
                    FromZeroReason::Disabled => "disabled",
                },
            ),
        }
    }

    /// Count one catch-up read in this mode.
    fn count(self, session_id: &str) {
        let (mode, reason) = self.labels();
        ah_hub_metrics::hub()
            .history_loads_total
            .with(&["session_events", "topic_history_stream", mode, reason])
            .inc();
        #[cfg(test)]
        GAP_READ_MODES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_string())
            .or_default()
            .push(self);
        #[cfg(not(test))]
        let _ = session_id;
    }
}

/// Each session's catch-up reads, by mode, in order (tests).
#[cfg(test)]
pub(crate) static GAP_READ_MODES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<GapReadMode>>>,
> = std::sync::LazyLock::new(Default::default);

/// Where the look-back search says to start reading a recording.
#[derive(Debug, PartialEq, Eq)]
enum LookbackStart {
    /// At the block `index` (of the header scan's list); `position` is the
    /// largest producer number the probes saw before it.
    Block { index: usize, position: u64 },
    /// The probes did not rise in the producer's order.
    NonMonotonic,
}

/// The largest `event_idx` among `events` that is not a stored row's
/// mirror (`row_keys`): the hub numbers its mirrors by its own count, so they
/// say nothing of the producer's position. `None`: the block holds only
/// mirrors.
fn producer_position(events: &[(u32, SessionEvent)], row_keys: &HashSet<u64>) -> Option<u64> {
    events
        .iter()
        .filter(|(_, event)| !row_keys.contains(&mirror_key(event)))
        .map(|(event_idx, _)| u64::from(*event_idx))
        .max()
}

/// The block of the recording at `path` (whose blocks start at `offsets`)
/// to read from for a look-back starting at producer number `lookback`:
/// the first block whose producer position is `lookback` or more, found by
/// bisection, one block before it (margin). A probe that meets a block of
/// mirrors only decodes the next one, up to the bisection's bound. The
/// probes' positions must rise with their blocks.
fn find_lookback_block(
    path: &std::path::Path,
    offsets: &[u64],
    lookback: u64,
    row_keys: &HashSet<u64>,
) -> anyhow::Result<LookbackStart> {
    let (mut lo, mut hi) = (0, offsets.len());
    let mut probes: Vec<(usize, u64)> = Vec::new();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut probed = None;
        let mut index = mid;
        while index < hi {
            let events = crate::ahr_events::IndexedEventBlocks::probe_block(path, offsets[index])?;
            if let Some(position) = producer_position(&events, row_keys) {
                probed = Some(position);
                break;
            }
            index += 1;
        }
        match probed {
            None => hi = mid,
            Some(position) => {
                probes.push((index, position));
                if position < lookback {
                    lo = index + 1;
                } else {
                    hi = index;
                }
            }
        }
    }
    probes.sort_unstable();
    if probes.windows(2).any(|pair| pair[1].1 < pair[0].1) {
        return Ok(LookbackStart::NonMonotonic);
    }
    let index = lo.saturating_sub(1).min(offsets.len().saturating_sub(1));
    let position = probes
        .iter()
        .filter(|(probed, _)| *probed < index)
        .map(|(_, position)| *position)
        .max()
        .unwrap_or(0);
    Ok(LookbackStart::Block { index, position })
}

/// The WARN of a catch-up whose look-back was exceeded: at most once a
/// session per [`LOOKBACK_WARN_EVERY`].
static LOOKBACK_WARNED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
> = std::sync::LazyLock::new(Default::default);

/// How often a session's exceeded look-back is logged at most.
const LOOKBACK_WARN_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// Log a session's exceeded look-back, unless it was within
/// [`LOOKBACK_WARN_EVERY`]. Returns whether it was logged.
fn warn_lookback_exceeded(
    session_id: &str,
    skew: u64,
    lookback: u64,
    cursor: Option<EventId>,
) -> bool {
    let now = std::time::Instant::now();
    {
        let mut warned = LOOKBACK_WARNED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if warned
            .get(session_id)
            .is_some_and(|last| now.duration_since(*last) < LOOKBACK_WARN_EVERY)
        {
            return false;
        }
        if warned.len() >= 4_096 {
            warned.retain(|_, last| now.duration_since(*last) < LOOKBACK_WARN_EVERY);
        }
        warned.insert(session_id.to_string(), now);
    }
    tracing::warn!(
        target: ah_hub_metrics::PERF_TARGET,
        event = "gap_read_lookback_exceeded",
        session_id,
        skew,
        lookback,
        cursor = ?cursor,
        "a direct session's catch-up met a mirror past its look-back; it reads this gap from \
         zero (HF-gap-read-from-offset)"
    );
    true
}

impl ProducerStream {
    /// The stream of `session_id` for a follower after `after`: its stored
    /// rows (one read) and its recording, read from the look-back
    /// `lookback` before the cursor (from zero without one), counted by
    /// mode. Read on the blocking pool (the search reads every block
    /// header); `None` when that pool did not run it.
    pub(crate) async fn open(
        state: &AppState,
        session_id: &str,
        after: Option<EventId>,
        lookback: u64,
        from_offset: bool,
    ) -> Option<Self> {
        let mut stream =
            Self::read(state, session_id, after.filter(|_| from_offset), lookback).await?;
        if !from_offset {
            stream.mode = GapReadMode::FromZero(FromZeroReason::Disabled);
            if let Some(after) = after {
                stream.shadow(after, lookback);
            }
        }
        // Exported like every history read, under its own read (0.6.18
        // HF-catch-up-bound), by mode (HF-gap-read-from-offset). It is not a
        // whole load (it holds a page, not the history), so the whole-load
        // count (`history_loads_of`) leaves it out.
        stream.mode.count(session_id);
        Some(stream)
    }

    /// The stream of `session_id` from zero, after a read from its
    /// look-back stopped for `reason`, counted as such.
    pub(crate) async fn reopen_from_zero(
        state: &AppState,
        session_id: &str,
        reason: FromZeroReason,
    ) -> Option<Self> {
        let mut stream = Self::read(state, session_id, None, GAP_LOOKBACK).await?;
        stream.mode = GapReadMode::FromZero(reason);
        stream.mode.count(session_id);
        Some(stream)
    }

    /// [`Self::open`], uncounted.
    async fn read(
        state: &AppState,
        session_id: &str,
        after: Option<EventId>,
        lookback: u64,
    ) -> Option<Self> {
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
        let path = super::sessions::session_ahr_events_path(state, session_id).await;
        on_blocking_pool(async move { Self::new_from(rows, path.as_deref(), after, lookback) })
            .await
    }

    /// The stream of the stored `rows` (`seq`, payload) and the recording at
    /// `path`, from zero, with [`assemble_producer_history`]'s ids and
    /// mirror rule.
    #[cfg(test)]
    pub(crate) fn new(rows: Vec<(u64, String)>, path: Option<&std::path::Path>) -> Self {
        Self::new_from(rows, path, None, GAP_LOOKBACK)
    }

    /// [`Self::new`] for a follower after `after`, read from the look-back
    /// `lookback` before it when it can be (HF-gap-read-from-offset): the
    /// rows anchored at `c - lookback` or later are kept, the older ones
    /// only as mirror keys, and the recording is read from the block the
    /// search finds. Each row's payload is parsed once.
    pub(crate) fn new_from(
        rows: Vec<(u64, String)>,
        path: Option<&std::path::Path>,
        after: Option<EventId>,
        lookback: u64,
    ) -> Self {
        let mut parsed = Vec::with_capacity(rows.len());
        for (seq, payload) in rows {
            let Some((anchor, event)) = crate::models::parse_stored_row(&payload) else {
                continue;
            };
            parsed.push((
                EventId::new(anchor, u32::try_from(seq).unwrap_or(u32::MAX)),
                mirror_key(&event),
                event,
            ));
        }
        // Stable: rows sharing an id keep their order, as the whole read's.
        parsed.sort_by_key(|(id, _, _)| *id);

        let mut mode = match after {
            None => GapReadMode::FromZero(FromZeroReason::NoCursor),
            Some(cursor) if cursor.seq <= lookback => {
                GapReadMode::FromZero(FromZeroReason::CursorBeforeLookback)
            }
            Some(_) => GapReadMode::FromOffset,
        };
        let lookback_start = after.map_or(0, |cursor| cursor.seq.saturating_sub(lookback));
        let mut start = None;
        if let (GapReadMode::FromOffset, Some(path)) = (mode, path) {
            let row_keys: HashSet<u64> = parsed.iter().map(|(_, key, _)| *key).collect();
            match crate::ahr_events::IndexedEventBlocks::block_offsets(path) {
                Err(error) => {
                    tracing::warn!("reading a direct session's block headers: {error:#}");
                    mode = GapReadMode::FromZero(FromZeroReason::NoIndex);
                }
                Ok(offsets) if offsets.is_empty() => {}
                Ok(offsets) => match find_lookback_block(path, &offsets, lookback_start, &row_keys)
                {
                    Err(error) => {
                        tracing::warn!("searching a direct session's recording: {error:#}");
                        mode = GapReadMode::FromZero(FromZeroReason::NoIndex);
                    }
                    Ok(LookbackStart::NonMonotonic) => {
                        mode = GapReadMode::FromZero(FromZeroReason::NonMonotonic);
                    }
                    Ok(LookbackStart::Block { index, position }) => {
                        start = Some((offsets[index], position));
                    }
                },
            }
        }
        let from_offset = mode == GapReadMode::FromOffset;

        let mut mirrored: std::collections::HashMap<u64, VecDeque<u64>> =
            std::collections::HashMap::new();
        let mut settled = HashSet::new();
        let mut stored = VecDeque::with_capacity(parsed.len());
        for (id, key, event) in parsed {
            if from_offset && id.seq < lookback_start {
                settled.insert(key);
                continue;
            }
            mirrored.entry(key).or_default().push_back(id.seq);
            stored.push_back((id, event));
        }
        let opened = path.map(|path| match start {
            Some((offset, _)) => crate::ahr_events::IndexedEventBlocks::open_at(path, offset),
            None => crate::ahr_events::IndexedEventBlocks::open(path),
        });
        let blocks = match opened {
            Some(Ok(blocks)) => Some(blocks),
            Some(Err(error)) => {
                tracing::warn!("opening a direct session's recording: {error:#}");
                None
            }
            None => None,
        };
        Self {
            rows: stored,
            mirrored,
            settled,
            blocks,
            recorded: VecDeque::new(),
            last_recorded: None,
            last_out: None,
            ahead: None,
            position: start.map_or(0, |(_, position)| position),
            lookback_start: if from_offset { lookback_start } else { 0 },
            cursor: after.filter(|_| from_offset),
            shadow: None,
            shadowed: None,
            stopped: None,
            mode,
            last_passed: None,
            streamed: 0,
            elapsed: std::time::Duration::ZERO,
            first_after: None,
            out_of_order: 0,
        }
    }

    /// Why a read from the look-back stopped, and for `lookback_exceeded`
    /// the skew's lower bound: the gap is then read from zero, after
    /// [`Self::last_passed`].
    pub(crate) fn fallback(&self) -> Option<(FromZeroReason, u64)> {
        self.stopped
    }

    /// Measure, in this read from zero, what a read from the look-back
    /// `lookback` before `after` would have done (reads from the look-back
    /// off): `ah_hub_gap_read_shadow_total{outcome}` at the read's end.
    pub(crate) fn shadow(&mut self, after: EventId, lookback: u64) {
        if after.seq > lookback {
            self.shadow = Some((after, after.seq - lookback));
        }
    }

    /// What a read from the look-back would have done: `None` when no
    /// shadow was asked; else the reason it would have fallen back, or
    /// `from_offset`.
    pub(crate) fn shadow_outcome(&self) -> Option<&'static str> {
        self.shadow.map(|_| {
            self.shadowed.map_or("from_offset", |reason| {
                GapReadMode::FromZero(reason).labels().1
            })
        })
    }

    /// Stop reading: the rest is read from zero ([`Self::fallback`]).
    fn stop(&mut self, reason: FromZeroReason, skew: u64) {
        self.stopped = Some((reason, skew));
        self.blocks = None;
        self.recorded.clear();
    }

    /// The last id passed into a page.
    pub(crate) fn last_passed(&self) -> Option<EventId> {
        self.last_passed
    }

    /// The rows kept as events, and the settled keys (tests: the bounds).
    #[cfg(test)]
    pub(crate) fn held_rows(&self) -> (usize, usize) {
        (self.rows.len(), self.settled.len())
    }

    /// Read blocks until one holds an event to pass, or the recording ends.
    fn refill(&mut self) {
        while self.recorded.is_empty() && self.stopped.is_none() {
            let Some(blocks) = self.blocks.as_mut() else {
                return;
            };
            match blocks.next_block() {
                Ok(Some(events)) => {
                    for (event_idx, event) in events {
                        let key = mirror_key(&event);
                        if let Some(anchor) =
                            self.mirrored.get_mut(&key).and_then(VecDeque::pop_front)
                        {
                            // A kept row's count taken at an id past the
                            // cursor: an upload before the look-back (not
                            // read) with the row's content may have taken it
                            // in a read from zero, which then sends this
                            // event here. Only such an event can differ, so
                            // the read stops only for it.
                            if self
                                .cursor
                                .is_some_and(|cursor| EventId::from(u64::from(event_idx)) > cursor)
                            {
                                self.stop(FromZeroReason::AmbiguousMirror, 0);
                                return;
                            }
                            ah_hub_metrics::hub()
                                .gap_read_mirror_skew
                                .with(&[])
                                .observe(self.position.saturating_sub(anchor) as f64);
                            // The shadow of a read from the look-back. A kept
                            // row (anchored from the look-back on) paired
                            // before the look-back was paired by an upload
                            // that read never sees, or paired past the cursor:
                            // either stops it (`ambiguous_mirror`). An older
                            // row's mirror read from the look-back on is a
                            // settled key and stops it (`lookback_exceeded`).
                            if let (Some((cursor, lookback_start)), None) =
                                (self.shadow, self.shadowed)
                            {
                                if anchor >= lookback_start
                                    && (self.position < lookback_start
                                        || EventId::from(u64::from(event_idx)) > cursor)
                                {
                                    self.shadowed = Some(FromZeroReason::AmbiguousMirror);
                                } else if anchor < lookback_start && self.position >= lookback_start
                                {
                                    self.shadowed = Some(FromZeroReason::LookbackExceeded);
                                }
                            }
                            continue;
                        }
                        if self.settled.contains(&key) {
                            // A row anchored before the look-back: its mirror
                            // (past the look-back), or a genuine repeat of
                            // it. Either way the read cannot prove the rest.
                            let skew = self.position.saturating_sub(self.lookback_start) + 1;
                            ah_hub_metrics::hub()
                                .gap_read_mirror_skew
                                .with(&[])
                                .observe(skew as f64);
                            self.stop(FromZeroReason::LookbackExceeded, skew);
                            return;
                        }
                        let id = EventId::from(u64::from(event_idx));
                        if self.last_recorded.is_some_and(|last| id < last) {
                            self.out_of_order += 1;
                        }
                        self.last_recorded = Some(id);
                        self.position = self.position.max(u64::from(event_idx));
                        self.recorded.push_back((id, event));
                    }
                }
                Ok(None) => self.blocks = None,
                Err(error) => {
                    tracing::warn!("reading a direct session's recording: {error:#}");
                    self.blocks = None;
                }
            }
        }
    }

    /// The next event in id order; of events sharing an id the first.
    fn pop(&mut self) -> Option<(EventId, SessionEvent)> {
        loop {
            self.refill();
            if self.stopped.is_some() {
                return None;
            }
            let take_row = match (self.rows.front(), self.recorded.front()) {
                (Some(row), Some(recorded)) => row.0 <= recorded.0,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => return None,
            };
            let item = if take_row {
                self.rows.pop_front()
            } else {
                self.recorded.pop_front()
            }?;
            if self.last_out == Some(item.0) {
                continue;
            }
            self.last_out = Some(item.0);
            return Some(item);
        }
    }

    fn peek_id(&mut self) -> Option<EventId> {
        if self.ahead.is_none() {
            self.ahead = self.pop();
        }
        self.ahead.as_ref().map(|(id, _)| *id)
    }

    /// The page `range` of the history, as [`page_of`] cuts it from the
    /// whole; the events before it are passed over, unkept. A read whose
    /// look-back stopped ends its page there, with `more` set
    /// ([`Self::fallback`]).
    pub(crate) fn page(&mut self, range: HistoryRange) -> HistoryPage {
        if self.streamed == 0 && self.first_after.is_none() {
            self.first_after = range.after;
        }
        let mut page = HistoryPage::default();
        while let Some(id) = self.peek_id() {
            if range.after.is_some_and(|after| id <= after) {
                self.ahead = None;
                continue;
            }
            if range.through.is_some_and(|through| id > through) {
                break;
            }
            if page.events.len() == range.limit {
                page.more = true;
                break;
            }
            if let Some(item) = self.ahead.take() {
                self.streamed += 1;
                self.last_passed = Some(item.0);
                page.events.push(item);
            }
            #[cfg(test)]
            MOST_STREAM_BUFFERED.fetch_max(
                self.recorded.len() + page.events.len() + 1,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        if self.stopped.is_some() {
            page.more = true;
        }
        page.source_last = self.last_out;
        page
    }
}

/// The rest of the page `range` from a read from zero, after a read from
/// the look-back stopped (`stopped`, its partial `page`): the new stream
/// passes over every id the partial page and earlier pages passed, so the
/// follower gets each event once, as a read from zero orders them
/// (HF-gap-read-from-offset).
fn continue_from_zero(
    stopped: &ProducerStream,
    mut fresh: ProducerStream,
    range: HistoryRange,
    mut page: HistoryPage,
) -> (ProducerStream, HistoryPage) {
    fresh.first_after = stopped.first_after;
    fresh.streamed = stopped.streamed;
    fresh.elapsed = stopped.elapsed;
    fresh.out_of_order = stopped.out_of_order;
    let after = match (range.after, stopped.last_passed()) {
        (Some(after), Some(passed)) => Some(after.max(passed)),
        (after, passed) => after.or(passed),
    };
    let rest = fresh.page(HistoryRange {
        after,
        limit: range.limit.saturating_sub(page.events.len()),
        ..range
    });
    page.events.extend(rest.events);
    page.more = rest.more;
    page.source_last = rest.source_last;
    (fresh, page)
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

/// Where a store-numbered gap is read from, given its evidence's `source`
/// (production hotfix HF-sse-resume, 0.6.18). A gap AFTER A CURSOR (a lagged
/// follower's resume, a client's reconnect with its last id) is paged from
/// the store's key unless the evidence is conclusive that the topic cannot
/// be served (`Unnumbered`): a store-numbered topic publishes each event at
/// its `session_events.seq` only after storing it (`DatabaseSessionStore::
/// append_and_broadcast_event`: `persist_event_to_sqlite_anchored`, then
/// `topic.publish_as(seq, …)`), so every event a follower of the topic can
/// have missed after an id it was sent is a stored row `(after, floor]` by
/// seq, whatever else the session's recording holds. The append path must
/// keep that order. Before (production 0.6.18), evidence that was merely
/// unproven (a busy session's summary behind its live file) read the whole
/// history (~250k events a load) for every lag. A follow from the start
/// keeps the evidence's source; a store that keeps no payloads by seq
/// cannot be paged.
pub(crate) fn resume_source(source: GapSource, after: Option<EventId>, pages: bool) -> GapSource {
    match source {
        GapSource::Whole if after.is_some() && pages => GapSource::Ranged,
        source => source,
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
    Some(HistoryPage {
        events,
        more,
        ..HistoryPage::default()
    })
}

/// At most this many whole-history reads of event streams run at once
/// (production hotfix HF-sse-body, 0.6.18): each holds a blocking thread, and
/// database connections, for as long as it takes, so a storm of reconnects
/// cannot take every one of them.
const WHOLE_HISTORY_READS: usize = 2;

static WHOLE_HISTORY_PERMITS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(WHOLE_HISTORY_READS));

/// A history read whole this long is named in the journal (`ah_hub_perf`).
const LARGE_HISTORY_EVENTS: usize = 10_000;

/// Run `read`, a read of a session's whole history, on the blocking pool
/// (HF-sse-body). Such a read is async I/O followed by synchronous work
/// linear in the history: the rows' JSON decode, a serialized key per event
/// to merge or number the sources, a sort. On an async worker that work ran
/// inside one poll of a stream (a follower's catch-up, its resume after a
/// lag) and held the worker for up to 35 s on production; on a blocking
/// thread the stream only waits for it. `None` when the read panicked.
async fn on_blocking_pool<T: Send + 'static>(
    read: impl std::future::Future<Output = T> + Send + 'static,
) -> Option<T> {
    let permit = WHOLE_HISTORY_PERMITS.acquire().await.ok()?;
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        // Held until the read ends, even when the follower is gone.
        let _permit = permit;
        handle.block_on(read)
    })
    .await
    .ok()
}

/// [`whole_history`] on the blocking pool ([`on_blocking_pool`]).
async fn whole_history_off_worker(
    state: &AppState,
    session_id: &str,
    numbering: Numbering,
    cursor: bool,
) -> Option<Vec<(EventId, SessionEvent)>> {
    let (state, session_id) = (state.clone(), session_id.to_string());
    on_blocking_pool(async move {
        let started = std::time::Instant::now();
        let history = whole_history(&state, &session_id, numbering).await;
        let events = history.as_ref().map_or(0, Vec::len);
        note_large_history(
            &session_id,
            "topic_history",
            numbering,
            cursor,
            events,
            started,
        );
        history
    })
    .await
    .flatten()
}

/// Name a large history a stream read whole: the session, its size and the
/// read's time, under `ah_hub_perf` (kept by production's journal).
fn note_large_history(
    session_id: &str,
    read: &'static str,
    numbering: Numbering,
    cursor: bool,
    events: usize,
    started: std::time::Instant,
) {
    if events > LARGE_HISTORY_EVENTS {
        let numbering = match numbering {
            Numbering::Store => "store",
            Numbering::Producer => "producer",
        };
        tracing::info!(
            target: ah_hub_metrics::PERF_TARGET,
            session_id,
            read,
            numbering,
            cursor = if cursor { "set" } else { "none" },
            events,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "an event stream read a session's history (off the async workers: HF-sse-body, \
             HF-sse-producer)"
        );
    }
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
                on_blocking_pool(async move {
                    let started = std::time::Instant::now();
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
                    note_large_history(
                        &session_id,
                        "topic_state_positions",
                        numbering,
                        true,
                        merged.len(),
                        started,
                    );
                    legacy_position(&numbered, &merged, id)
                })
                .await
                .flatten()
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
    let mut mirrored: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let mut history = Vec::with_capacity(rows.len() + recorded.len());
    for (seq, payload) in rows {
        // One parse a row (HF-gap-read-from-offset).
        let Some((anchor, event)) = crate::models::parse_stored_row(&payload) else {
            continue;
        };
        *mirrored.entry(mirror_key(&event)).or_default() += 1;
        history.push((
            EventId::new(anchor, u32::try_from(seq).unwrap_or(u32::MAX)),
            event,
        ));
    }
    for (event_idx, event) in recorded {
        if let Some(count) = mirrored.get_mut(&mirror_key(&event)) {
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

/// A subscription and the frames to send before its live events: the first
/// page of the history gap, and the rest of the gap to page through before
/// the ring's backlog, or the backlog itself when there is no gap.
struct CaughtUp {
    subscription: Subscription,
    frames: VecDeque<Frame>,
    paging: Option<Paging>,
    /// The first page could not be read: the stream ends after `frames`.
    end: bool,
}

/// A history gap being paged through ([`next_page`]): the last id read, the
/// gap's end, and the ring's backlog, sent after the gap's last page.
struct Paging {
    after: Option<EventId>,
    through: Option<EventId>,
    backlog: Vec<Arc<EncodedEvent>>,
    /// The cursor a follower named past a producer topic's restart mark
    /// ([`Subscription::past_mark`]): when the gap ends, a source whose last
    /// id is below it means the cursor was past everything the session
    /// holds, and the follower is clamped (hff26).
    past_mark: Option<EventId>,
}

/// What [`next_page`] made of the gap's next page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageRead {
    /// Read (or no gap to read).
    Read,
    /// The read failed: this stream ends, after a `lagged` frame naming the
    /// last id it passed, and its client reconnects from it. The topic keeps
    /// serving its other followers.
    Failed,
    /// The gap cannot be numbered like the topic: the topic is now
    /// history-only.
    Unnumbered,
}

/// Count an event stream resumed past what its topic had published
/// (`ah_hub_event_stream_cursor_ahead_total`).
fn count_cursor_ahead(outcome: &str) {
    ah_hub_metrics::hub().event_stream_cursor_ahead_total.with(&[outcome]).inc();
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
) -> Option<CaughtUp> {
    let mut subscription = topic.subscribe(after);
    if subscription.history_only.is_some() {
        return None;
    }
    let mut frames = VecDeque::new();
    if subscription.cursor_ahead {
        // An id past everything the topic published (another hub's, or a
        // numbering the session no longer has): resumed after the latest, as
        // `subscribe` clamped it, never replayed from the start. The
        // `lagged` frame names that latest id; one below the id the client
        // sent tells it that it holds events the session does not
        // (REST-Service/API.md, "Resume by id", hff26).
        count_cursor_ahead("clamped");
        frames.push_back(lagged_frame(subscription.last_id()));
    }
    let after = subscription.history.map_or(after, |gap| gap.after);
    let backlog = std::mem::take(&mut subscription.backlog);
    let mut paging = None;
    let mut end = false;
    match subscription.history {
        // The history read gives each event the id the topic gives it, so the
        // handover to the ring has no gap and no duplicate.
        Some(gap) => {
            paging = Some(Paging {
                after,
                through: gap.through,
                backlog,
                past_mark: subscription.past_mark.then_some(after).flatten(),
            });
            // HF-catch-up-queue: the first page is read before the stream is
            // answered (so a gap the topic cannot number is still left to the
            // legacy stream), but a read that would wait for a hold defers
            // instead (a `pending` page): the stream is answered at once and
            // waits for its hold inside it, kept alive meanwhile.
            match MAY_DEFER
                .scope(
                    true,
                    next_page(
                        history,
                        topic,
                        cursor,
                        policy,
                        &mut subscription,
                        &mut paging,
                        &mut frames,
                    ),
                )
                .await
            {
                PageRead::Read => {}
                PageRead::Failed => {
                    paging = None;
                    end = true;
                }
                PageRead::Unnumbered => return None,
            }
        }
        None => push_backlog(&mut frames, backlog, cursor, policy),
    }
    Some(CaughtUp {
        subscription,
        frames,
        paging,
        end,
    })
}

fn push_backlog(
    frames: &mut VecDeque<Frame>,
    backlog: Vec<Arc<EncodedEvent>>,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
) {
    for event in backlog {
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
async fn next_page(
    history: &HistoryReader,
    topic: &ActiveSession,
    cursor: &StreamCursor,
    policy: RedactionPolicy,
    subscription: &mut Subscription,
    paging: &mut Option<Paging>,
    frames: &mut VecDeque<Frame>,
) -> PageRead {
    let Some(gap) = paging.as_mut() else {
        return PageRead::Read;
    };
    let numbering = topic.numbering().unwrap_or(Numbering::Store);
    let range = HistoryRange {
        after: gap.after,
        through: gap.through,
        limit: HISTORY_PAGE,
        high_water: topic.last_seq(),
    };
    let Some(page) = history(topic.id().to_string(), numbering, range).await else {
        // One failed read ends this stream only: its client reconnects from
        // the last id it was passed (REST-Service/API.md, "Resume by id",
        // hff26). Before, it turned the topic history-only for its life.
        frames.push_back(lagged_frame(gap.after));
        return PageRead::Failed;
    };
    if page.unnumbered {
        topic.serve_from_history(HistoryOnlyReason::Unnumbered);
        return PageRead::Unnumbered;
    }
    if page.pending {
        // Deferred until a hold frees (HF-catch-up-queue): nothing read yet;
        // the stream asks again, and then waits, once it is answered.
        return PageRead::Read;
    }
    let last_page = !page.more || page.events.is_empty();
    let source_last = page.source_last;
    for (id, event) in page.events {
        if gap.after.is_some_and(|after| id <= after)
            || gap.through.is_some_and(|through| id > through)
        {
            continue;
        }
        gap.after = Some(id);
        subscription.mark_delivered(id);
        if cursor.keeps(&event) {
            frames.push_back(frame(id, encode(&event, policy)));
        }
    }
    if last_page {
        if let Some(gap) = paging.take() {
            if let Some(through) = gap.through {
                subscription.mark_delivered(through);
            }
            if let Some(named) = gap.past_mark {
                if source_last.is_none_or(|last| last < named) {
                    // Past everything the session holds: clamped to its
                    // latest, so the live events after it still arrive.
                    count_cursor_ahead("clamped");
                    subscription.clamp_to(source_last);
                    frames.push_back(lagged_frame(source_last));
                } else {
                    count_cursor_ahead("resumed");
                }
            }
            push_backlog(frames, gap.backlog, cursor, policy);
        }
    }
    PageRead::Read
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
                )
                .await;
                match read {
                    PageRead::Read => {}
                    // Its `lagged` frame is queued: end after it, and the
                    // client reconnects from the last id it was passed.
                    PageRead::Failed => {
                        self.paging = None;
                        self.subscription = None;
                    }
                    PageRead::Unnumbered => {
                        // Not servable from the topic any more, mid-gap: end
                        // as an unresumable lag does, after the last id passed.
                        let after = subscription.last_id();
                        self.paging = None;
                        self.frames.push_back(lagged_frame(after));
                        self.end_after_lag(after).await;
                    }
                }
                continue;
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
                            paging,
                            end,
                        }) => {
                            self.subscription = (!end).then_some(subscription);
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
/// from; the caller then uses its legacy stream, which reads the session's
/// whole history: counted, by why, on
/// `ah_hub_event_stream_history_replays_total` (HF-replay-filter).
pub(crate) async fn topic_event_stream(
    state: &AppState,
    session_id: &str,
    cursor: StreamCursor,
    policy: RedactionPolicy,
) -> Option<TopicStreams> {
    let Some(topic) = state.session_store.follower_topic(session_id).await else {
        count_history_replay("no_topic");
        return None;
    };
    let warmth = warmth_stream(&topic);
    let declined = Arc::clone(&topic);
    let Some(frames) = follow_topic(
        topic,
        state_history(state),
        state_positions(state),
        cursor,
        policy,
    )
    .await
    else {
        // The topic serves from history only ([`catch_up`]: a failed read ends
        // only its stream, hff26, so only a history-only topic declines).
        if let Some(reason) = declined.history_only() {
            count_history_replay(reason.as_str());
        }
        return None;
    };
    Some(TopicStreams {
        timeline: Box::pin(frames.map(Frame::into_event)),
        warmth,
    })
}

/// `ah_hub_event_stream_history_replays_total{reason}`: one session-events
/// stream served from the stored history instead of the topic.
fn count_history_replay(reason: &'static str) {
    ah_hub_metrics::hub().event_stream_history_replays_total.with(&[reason]).inc();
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
        paging,
        end,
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
        subscription: (!end).then_some(subscription),
        frames,
        paging,
    };
    Some(Box::pin(stream::unfold(follow, |mut follow| async move {
        let frame = follow.next().await?;
        Some((frame, follow))
    })))
}

#[cfg(test)]
#[path = "topic_event_stream_tests.rs"]
mod tests;
