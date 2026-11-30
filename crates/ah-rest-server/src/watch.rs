// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session watch streams (`specs/REST-Service/API.md` § Session watch streams,
//! approved 2026-11-17; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! `GET /api/v1/sessions/{id}/watch?level=card|detail` pushes a session's
//! card figures (`level=card`: status, awaits-input and the compact cost) or
//! those plus its usage summary (`level=detail`). The first frame is a
//! `snapshot`; later frames are `change`s, and a change is sent at most once
//! per [`SUMMARY_INTERVAL`] per stream.
//!
//! This module is free of HTTP: [`WatchStreamer`] decides what each frame
//! carries, [`WatchLimits`] counts the open streams. The route is
//! `crate::handlers::watch`. Nothing here writes: a frame is derived when it
//! is sent and is never published on the session's event broadcaster, passed
//! to the `AhrEventWriterRegistry` or kept in any store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_llm_cost::PriceTable;
use ah_rest_api_contract::{
    SessionEvent, SessionListCost, SessionStatus, SessionUsageSummary, SessionWatchCard,
    WATCH_CHANGE_SSE_EVENT, WATCH_LEVEL_DETAIL, WATCH_SNAPSHOT_SSE_EVENT,
};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::usage_summary::{
    SUMMARY_INTERVAL, UsageSummaryState, list_cost, normalized_figures, now_ms, rate_is_running,
};

/// Open streams one credential may hold (API.md § Session watch streams).
pub const MAX_STREAMS_PER_CREDENTIAL: usize = 64;

/// Open streams one session may have (API.md § Session watch streams).
pub const MAX_STREAMS_PER_SESSION: usize = 8;

/// The `Retry-After` of a refused stream, seconds. The contract asks for the
/// header and does not fix its value; this is the server's choice.
pub const RETRY_AFTER_SECS: u64 = 5;

/// The open watch streams, counted per credential and per session. A
/// [`WatchPermit`] holds one count until it is dropped, which is when its
/// stream's response ends (the client closed it, or the server stopped it).
#[derive(Debug, Default)]
pub struct WatchLimits {
    counts: Mutex<OpenCounts>,
}

#[derive(Debug, Default)]
struct OpenCounts {
    by_credential: HashMap<[u8; 32], usize>,
    by_session: HashMap<String, usize>,
}

/// A stream was refused: its credential or its session is at its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitExceeded;

impl WatchLimits {
    /// A count for one stream of `session_id` opened with `credential` (a
    /// digest of the credential, so no token is held here), or
    /// [`LimitExceeded`] when either limit would be passed.
    pub fn acquire(
        self: &Arc<Self>,
        credential: [u8; 32],
        session_id: &str,
    ) -> Result<WatchPermit, LimitExceeded> {
        let mut counts = self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let by_credential = counts.by_credential.get(&credential).copied().unwrap_or(0);
        let by_session = counts.by_session.get(session_id).copied().unwrap_or(0);
        if by_credential >= MAX_STREAMS_PER_CREDENTIAL || by_session >= MAX_STREAMS_PER_SESSION {
            return Err(LimitExceeded);
        }
        *counts.by_credential.entry(credential).or_insert(0) += 1;
        *counts.by_session.entry(session_id.to_string()).or_insert(0) += 1;
        Ok(WatchPermit {
            limits: Arc::clone(self),
            credential,
            session_id: session_id.to_string(),
        })
    }

    /// Open streams of `session_id` across all credentials.
    pub fn open_for_session(&self, session_id: &str) -> usize {
        let counts = self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        counts.by_session.get(session_id).copied().unwrap_or(0)
    }

    /// Open streams of `credential`.
    pub fn open_for_credential(&self, credential: [u8; 32]) -> usize {
        let counts = self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        counts.by_credential.get(&credential).copied().unwrap_or(0)
    }
}

/// One open stream's count; dropping it gives the count back.
#[derive(Debug)]
pub struct WatchPermit {
    limits: Arc<WatchLimits>,
    credential: [u8; 32],
    session_id: String,
}

impl Drop for WatchPermit {
    fn drop(&mut self) {
        let mut counts = self.limits.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        release(&mut counts.by_credential, &self.credential);
        release(&mut counts.by_session, &self.session_id);
    }
}

/// Decrement `key`'s count and drop its entry at zero.
fn release<K: std::hash::Hash + Eq + Clone>(counts: &mut HashMap<K, usize>, key: &K) {
    if let Some(count) = counts.get_mut(key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(key);
        }
    }
}

/// The figure a card displays for `cost` under the viewer's Show real cost
/// choice: the real figure with its `~` mark when the real cost is chosen,
/// else the API-equivalent figure unmarked (Session-Viewer-Status-Bar.md §
/// Segments).
pub fn displayed_cost(cost: &SessionListCost, show_real_cost: bool) -> (u64, bool) {
    if show_real_cost {
        (cost.real_micro_usd, cost.real_approximate)
    } else {
        (cost.api_equivalent_micro_usd, false)
    }
}

/// What a card shows, as a comparison key: a card frame is sent when this
/// changes (API.md § Session watch streams, `card`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DisplayedCard {
    status: Option<SessionStatus>,
    awaits_input: bool,
    cost: Option<(u64, bool)>,
}

fn displayed_card(card: &SessionWatchCard, show_real_cost: bool) -> DisplayedCard {
    DisplayedCard {
        status: card.status.clone(),
        awaits_input: card.awaits_input,
        cost: card.cost.as_ref().map(|cost| displayed_cost(cost, show_real_cost)),
    }
}

/// The session's status and awaits-input state, as the store holds them now.
/// `status` is `None` for a session this hub holds no row for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CardFacts {
    pub status: Option<SessionStatus>,
    pub awaits_input: bool,
}

/// Reads the facts a card shows. Returns `None` when they cannot be read now;
/// the streamer then keeps the last facts it had.
pub type FactsReader = Box<dyn FnMut() -> BoxFuture<'static, Option<CardFacts>> + Send>;

/// One frame of a watch stream.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchFrame {
    /// The complete object at the stream's level, sent first.
    Snapshot(Value),
    /// A later change: the complete card for `level=card`, the changed fields
    /// for `level=detail`.
    Change(Value),
}

impl WatchFrame {
    /// The SSE event name of the frame.
    pub fn event(&self) -> &'static str {
        match self {
            WatchFrame::Snapshot(_) => WATCH_SNAPSHOT_SSE_EVENT,
            WatchFrame::Change(_) => WATCH_CHANGE_SSE_EVENT,
        }
    }

    /// The frame's JSON `data`.
    pub fn data(&self) -> &Value {
        match self {
            WatchFrame::Snapshot(data) | WatchFrame::Change(data) => data,
        }
    }
}

/// The state of one watch stream's last computation.
struct Computed {
    card: SessionWatchCard,
    summary: SessionUsageSummary,
}

enum Phase {
    First,
    Running,
}

/// The frames of one watch stream, under the coalescing rules of API.md
/// § Session watch streams:
///
/// - the first frame is a `snapshot`, at once, whatever the session is doing;
/// - a `card` change is sent when the displayed figures change (status,
///   awaits-input, the displayed cost with its mark) and carries the complete
///   card; a `detail` change is sent when a card field or a summary field
///   changes and carries the changed fields, `asOfMs` always;
/// - the summary is recomputed when a session event arrives and, for a
///   `detail` stream while a rate is not zero, every [`SUMMARY_INTERVAL`];
/// - at most one `change` per [`SUMMARY_INTERVAL`]: a change found inside it is
///   sent when it ends with the figures of that moment, so the latest wins;
/// - a frame whose figures equal the last one sent is not sent.
///
/// The stream never ends by itself: with nothing left to follow it stays open
/// until the client closes it, and its keep-alive says it is alive.
/// What a stream prices subscription requests with at each computation: the
/// organization's plan-cost estimates as the server holds them then
/// (`crate::handlers::account_limits::plan_estimates_now`), so a stream opened
/// before the listing was computed gains the estimates when it is.
pub type PlanSource = Box<dyn Fn() -> ah_llm_cost::session_cost::PlanEstimates + Send + Sync>;

pub struct WatchStreamer {
    session_id: String,
    detail: bool,
    show_real_cost: bool,
    state: UsageSummaryState,
    facts: CardFacts,
    reader: FactsReader,
    sources: Option<BoxStream<'static, SessionEvent>>,
    sources_done: bool,
    price_table: &'static PriceTable,
    plan_source: Option<PlanSource>,
    phase: Phase,
    /// The card the client holds (the displayed figures are compared with it).
    last_card: Option<SessionWatchCard>,
    /// The summary the client holds (`detail` only).
    last_summary: Option<SessionUsageSummary>,
    last_sent_at: Instant,
    last_check: Instant,
    dirty: bool,
    ticking: bool,
}

impl WatchStreamer {
    /// A stream of `session_id` at `level` (`detail` or card), starting from
    /// `state` (the usage records the caller may read now), following
    /// `sources` (`None`: nothing is followed) and reading the card facts with
    /// `reader`. `show_real_cost` is the viewer's choice.
    pub fn new(
        session_id: impl Into<String>,
        level: &str,
        show_real_cost: bool,
        state: UsageSummaryState,
        reader: FactsReader,
        sources: Option<BoxStream<'static, SessionEvent>>,
        price_table: &'static PriceTable,
    ) -> Self {
        let now = Instant::now();
        Self {
            session_id: session_id.into(),
            detail: level == WATCH_LEVEL_DETAIL,
            show_real_cost,
            state,
            facts: CardFacts::default(),
            reader,
            sources_done: sources.is_none(),
            sources,
            price_table,
            plan_source: None,
            phase: Phase::First,
            last_card: None,
            last_summary: None,
            last_sent_at: now,
            last_check: now,
            dirty: false,
            ticking: false,
        }
    }

    /// Price subscription requests with what `source` gives at each
    /// computation (without one, with the estimates the starting state
    /// holds).
    pub fn with_plan_source(mut self, source: PlanSource) -> Self {
        self.plan_source = Some(source);
        self
    }

    async fn compute(&mut self) -> Computed {
        if let Some(facts) = (self.reader)().await {
            self.facts = facts;
        }
        // Only a stream with a subscription request to price asks for the
        // estimates (see `handlers::usage_summary::start_state`).
        if let Some(source) = &self.plan_source {
            if self.state.has_subscription_requests() {
                self.state.set_plan_estimates(source());
            }
        }
        let summary = self.state.summary(&self.session_id, now_ms(), self.price_table);
        self.last_check = Instant::now();
        self.ticking = self.detail && rate_is_running(&summary);
        self.dirty = false;
        let card = SessionWatchCard {
            status: self.facts.status.clone(),
            awaits_input: self.facts.awaits_input,
            cost: list_cost(&summary),
        };
        Computed { card, summary }
    }

    /// The `snapshot` frame of `computed`.
    fn snapshot(&self, computed: &Computed) -> WatchFrame {
        let mut data = self.base_data();
        merge_card(&mut data, &computed.card);
        if self.detail {
            data.insert(
                "summary".to_string(),
                serde_json::to_value(&computed.summary).unwrap_or(Value::Null),
            );
        }
        WatchFrame::Snapshot(Value::Object(data))
    }

    fn base_data(&self) -> Map<String, Value> {
        let mut data = Map::new();
        data.insert(
            "sessionId".to_string(),
            Value::String(self.session_id.clone()),
        );
        let level = if self.detail { "detail" } else { "card" };
        data.insert("level".to_string(), Value::String(level.to_string()));
        data
    }

    /// The change frame for `computed` against what the client holds, or
    /// `None` when nothing it shows changed.
    fn change(&self, computed: &Computed) -> Option<WatchFrame> {
        let prev_card = self.last_card.as_ref();
        if !self.detail {
            let changed = match prev_card {
                None => true,
                Some(prev) => {
                    displayed_card(prev, self.show_real_cost)
                        != displayed_card(&computed.card, self.show_real_cost)
                }
            };
            if !changed {
                return None;
            }
            let mut data = self.base_data();
            merge_card(&mut data, &computed.card);
            return Some(WatchFrame::Change(Value::Object(data)));
        }
        let card_changed = prev_card.is_none_or(|prev| prev != &computed.card);
        let summary_changed = self
            .last_summary
            .as_ref()
            .is_none_or(|prev| normalized_figures(prev) != normalized_figures(&computed.summary));
        if !card_changed && !summary_changed {
            return None;
        }
        let mut data = self.base_data();
        if let Some(prev) = prev_card {
            if prev.status != computed.card.status {
                data.insert(
                    "status".to_string(),
                    serde_json::to_value(&computed.card.status).unwrap_or(Value::Null),
                );
            }
            if prev.awaits_input != computed.card.awaits_input {
                data.insert(
                    "awaitsInput".to_string(),
                    Value::Bool(computed.card.awaits_input),
                );
            }
            if prev.cost != computed.card.cost {
                // `null` tells a client that the figure is gone (no usage
                // source any more); a card frame omits it instead.
                data.insert(
                    "cost".to_string(),
                    serde_json::to_value(&computed.card.cost).unwrap_or(Value::Null),
                );
            }
        } else {
            merge_card(&mut data, &computed.card);
        }
        data.insert(
            "summary".to_string(),
            Value::Object(changed_summary_fields(
                self.last_summary.as_ref(),
                &computed.summary,
            )),
        );
        Some(WatchFrame::Change(Value::Object(data)))
    }

    /// Compute the figures and record what was sent when a frame is due.
    /// `Some` is the frame to send; `None` means nothing changed.
    fn emit(&mut self, computed: Computed) -> Option<WatchFrame> {
        let frame = self.change(&computed)?;
        self.last_card = Some(computed.card);
        self.last_summary = Some(computed.summary);
        self.last_sent_at = Instant::now();
        Some(frame)
    }

    /// When the next computation is due, if one is.
    fn due(&self) -> Option<Instant> {
        let not_before = self.last_sent_at + SUMMARY_INTERVAL;
        if self.dirty {
            Some(not_before)
        } else if self.ticking {
            Some((self.last_check + SUMMARY_INTERVAL).max(not_before))
        } else {
            None
        }
    }

    /// The next frame of the stream. It waits for the next frame and never
    /// returns `None`: a stream with nothing to follow stays open until the
    /// client closes it.
    pub async fn next_frame(&mut self) -> WatchFrame {
        if matches!(self.phase, Phase::First) {
            self.phase = Phase::Running;
            let computed = self.compute().await;
            let frame = self.snapshot(&computed);
            self.last_card = Some(computed.card);
            self.last_summary = Some(computed.summary);
            self.last_sent_at = Instant::now();
            return frame;
        }
        loop {
            let due = self.due();
            let following = self.sources.is_some() && !self.sources_done;
            if !following && due.is_none() {
                futures::future::pending::<()>().await;
            }
            tokio::select! {
                event = async {
                    match self.sources.as_mut() {
                        Some(sources) => sources.next().await,
                        None => futures::future::pending().await,
                    }
                }, if following => match event {
                    Some(event) => {
                        self.state.fold(&event);
                        self.dirty = true;
                    }
                    None => self.sources_done = true,
                },
                () = async {
                    match due {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => futures::future::pending().await,
                    }
                }, if due.is_some() => {
                    let computed = self.compute().await;
                    if let Some(frame) = self.emit(computed) {
                        return frame;
                    }
                }
            }
        }
    }
}

/// What wakes a card stream ([`CardStreamer`]): something that may have
/// moved its figures. `true`: the session's wait state may have moved too,
/// so the reader reads it again.
pub type CardChanges = BoxStream<'static, bool>;

/// Reads a card's figures now; `true` reads the session's wait state again
/// (else the last one read is kept).
pub type CardReader = Box<dyn FnMut(bool) -> BoxFuture<'static, SessionWatchCard> + Send>;

/// The frames of one `level=card` stream whose figures are read, not folded
/// (HHP-M4 F8): a [`CardReader`] reads them from what the hub keeps current
/// (the session's topic, its usage fold, its wait row), and [`CardChanges`]
/// says when to read them again. The frames follow [`WatchStreamer`]'s card
/// rules: a `snapshot` at once; a `change` carrying the complete card when a
/// displayed figure changes; at most one `change` per [`SUMMARY_INTERVAL`],
/// with the figures of its end.
///
/// A change signal may come before its figures settle (a topic's metadata
/// moves when an event is published, its usage fold a moment later), so
/// each read after a change is followed by one more a [`SUMMARY_INTERVAL`]
/// later, which sends nothing unless a figure moved.
pub struct CardStreamer {
    session_id: String,
    show_real_cost: bool,
    reader: CardReader,
    changes: Option<CardChanges>,
    first: bool,
    last_card: Option<SessionWatchCard>,
    last_sent_at: Instant,
    /// A change arrived since the last read: whether it may have moved the
    /// wait state.
    pending: Option<bool>,
    /// The follow-up read after a change was read: when, and whether it
    /// reads the wait state.
    settle: Option<(Instant, bool)>,
}

impl CardStreamer {
    /// A card stream of `session_id`, reading its figures with `reader`
    /// when `changes` says (`None`: the figures are final, as an ended
    /// session's are, and only the snapshot is sent).
    pub fn new(
        session_id: impl Into<String>,
        show_real_cost: bool,
        reader: CardReader,
        changes: Option<CardChanges>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            show_real_cost,
            reader,
            changes,
            first: true,
            last_card: None,
            last_sent_at: Instant::now(),
            pending: None,
            settle: None,
        }
    }

    fn frame_data(&self, card: &SessionWatchCard) -> Value {
        let mut data = Map::new();
        data.insert(
            "sessionId".to_string(),
            Value::String(self.session_id.clone()),
        );
        data.insert("level".to_string(), Value::String("card".to_string()));
        merge_card(&mut data, card);
        Value::Object(data)
    }

    /// The next frame of the stream. It waits for the next frame and never
    /// returns `None`: a stream with nothing to follow stays open until the
    /// client closes it.
    pub async fn next_frame(&mut self) -> WatchFrame {
        if self.first {
            self.first = false;
            let card = (self.reader)(true).await;
            let frame = WatchFrame::Snapshot(self.frame_data(&card));
            self.last_card = Some(card);
            self.last_sent_at = Instant::now();
            return frame;
        }
        loop {
            let not_before = self.last_sent_at + SUMMARY_INTERVAL;
            let due = match (self.pending, self.settle) {
                (Some(_), _) => Some(not_before),
                (None, Some((at, _))) => Some(at.max(not_before)),
                (None, None) => None,
            };
            let following = self.changes.is_some();
            if !following && due.is_none() {
                futures::future::pending::<()>().await;
            }
            tokio::select! {
                change = async {
                    match self.changes.as_mut() {
                        Some(changes) => changes.next().await,
                        None => futures::future::pending().await,
                    }
                }, if following => match change {
                    Some(wait) => self.pending = Some(self.pending.unwrap_or(false) || wait),
                    None => self.changes = None,
                },
                () = async {
                    match due {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => futures::future::pending().await,
                    }
                }, if due.is_some() => {
                    let wait = match self.pending.take() {
                        Some(wait) => {
                            self.settle = Some((Instant::now() + SUMMARY_INTERVAL, wait));
                            wait
                        }
                        None => self.settle.take().is_some_and(|(_, wait)| wait),
                    };
                    let card = (self.reader)(wait).await;
                    let changed = self.last_card.as_ref().is_none_or(|prev| {
                        displayed_card(prev, self.show_real_cost)
                            != displayed_card(&card, self.show_real_cost)
                    });
                    if changed {
                        let frame = WatchFrame::Change(self.frame_data(&card));
                        self.last_card = Some(card);
                        self.last_sent_at = Instant::now();
                        return frame;
                    }
                }
            }
        }
    }
}

/// The card fields of `card` in `data`: `status` when known, `awaitsInput`,
/// and `cost` when there is one.
fn merge_card(data: &mut Map<String, Value>, card: &SessionWatchCard) {
    if let Ok(Value::Object(fields)) = serde_json::to_value(card) {
        data.extend(fields);
    }
}

/// The top-level fields of `summary` that differ from `previous` (`asOfMs`
/// always), each with its complete value, as a detail `change` carries them.
/// A rate history's trailing empty buckets are not a difference.
fn changed_summary_fields(
    previous: Option<&SessionUsageSummary>,
    summary: &SessionUsageSummary,
) -> Map<String, Value> {
    let mut changed = Map::new();
    changed.insert("asOfMs".to_string(), Value::from(summary.as_of_ms));
    let Ok(current_raw) = serde_json::to_value(summary) else {
        return changed;
    };
    let current_norm = serde_json::to_value(normalized_figures(summary)).unwrap_or(Value::Null);
    let previous_norm = previous
        .map(|prev| serde_json::to_value(normalized_figures(prev)).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    if let (Value::Object(norm), Value::Object(raw)) = (&current_norm, &current_raw) {
        for (key, value) in norm {
            if key == "asOfMs" {
                continue;
            }
            let before = previous_norm.get(key);
            if before != Some(value) {
                if let Some(raw_value) = raw.get(key) {
                    changed.insert(key.clone(), raw_value.clone());
                }
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    //! The pure parts: the limits, the displayed figure and the frame rules.
    //! The streamer is driven with no server and no store: its reader returns
    //! fixed facts and its sources are channels the test writes to, which is
    //! justified because the rules under test are about the frames, and the
    //! records and the stores are covered by the integration tests.

    use super::*;

    /// HHP-M4 F8: a card read right at its change signal may not see the
    /// figure yet (the usage fold moves a moment after the topic); the
    /// follow-up read one interval later sends it. A signal that moved no
    /// displayed figure sends nothing.
    #[tokio::test(start_paused = true)]
    async fn a_card_change_that_settles_after_its_signal_is_sent_by_the_follow_up_read() {
        let reads = Arc::new(Mutex::new(vec![
            // The snapshot, the read at the signal (not settled yet), the
            // follow-up read (settled).
            (None, 1),
            (None, 1),
            (None, 2),
        ]));
        let waits = Arc::new(Mutex::new(Vec::new()));
        let reader: CardReader = {
            let (reads, waits) = (Arc::clone(&reads), Arc::clone(&waits));
            Box::new(move |wait| {
                waits.lock().unwrap().push(wait);
                let (status, api) = {
                    let mut reads = reads.lock().unwrap();
                    if reads.len() > 1 {
                        reads.remove(0)
                    } else {
                        reads[0].clone()
                    }
                };
                Box::pin(async move {
                    SessionWatchCard {
                        status,
                        awaits_input: false,
                        cost: Some(cost(api, api, false)),
                    }
                })
            })
        };
        let (signal, signals) = tokio::sync::mpsc::unbounded_channel();
        let changes: CardChanges =
            tokio_stream::wrappers::UnboundedReceiverStream::new(signals).boxed();
        let mut card = CardStreamer::new("ses-settle", true, reader, Some(changes));
        let started = Instant::now();
        assert!(matches!(card.next_frame().await, WatchFrame::Snapshot(_)));
        signal.send(true).unwrap();
        let WatchFrame::Change(data) = card.next_frame().await else {
            panic!("a change");
        };
        assert_eq!(data["cost"]["apiEquivalentMicroUsd"], 2);
        // Coalesced: the read at the signal waited for the interval, and the
        // follow-up one interval more.
        assert_eq!(started.elapsed(), 2 * SUMMARY_INTERVAL);
        // The snapshot and the signal read the wait state; the follow-up read
        // keeps the signal's choice.
        assert_eq!(*waits.lock().unwrap(), vec![true, true, true]);
        // A signal that moves nothing sends no frame.
        signal.send(false).unwrap();
        assert!(
            tokio::time::timeout(5 * SUMMARY_INTERVAL, card.next_frame()).await.is_err(),
            "no displayed figure moved"
        );
    }

    #[test]
    fn a_count_is_refused_past_the_credential_limit() {
        let limits = Arc::new(WatchLimits::default());
        let credential = [7u8; 32];
        let mut permits = Vec::new();
        for n in 0..MAX_STREAMS_PER_CREDENTIAL {
            // One session per stream so the per-session limit does not bite.
            permits.push(limits.acquire(credential, &format!("ses-{n}")).expect("admitted"));
        }
        assert_eq!(limits.open_for_credential(credential), 64);
        assert_eq!(
            limits.acquire(credential, "ses-extra").unwrap_err(),
            LimitExceeded
        );
        drop(permits.pop());
        assert!(limits.acquire(credential, "ses-extra").is_ok());
    }

    #[test]
    fn a_count_is_refused_past_the_session_limit_for_any_credential() {
        let limits = Arc::new(WatchLimits::default());
        let mut permits = Vec::new();
        for n in 0..MAX_STREAMS_PER_SESSION {
            permits.push(limits.acquire([n as u8; 32], "ses-one").expect("admitted"));
        }
        assert_eq!(limits.open_for_session("ses-one"), 8);
        assert_eq!(
            limits.acquire([200u8; 32], "ses-one").unwrap_err(),
            LimitExceeded
        );
        // Another session is not affected by this one's limit.
        assert!(limits.acquire([200u8; 32], "ses-two").is_ok());
    }

    #[test]
    fn dropping_the_last_permit_leaves_no_entry() {
        let limits = Arc::new(WatchLimits::default());
        let permit = limits.acquire([1u8; 32], "ses-gone").expect("admitted");
        drop(permit);
        assert_eq!(limits.open_for_session("ses-gone"), 0);
        assert_eq!(limits.open_for_credential([1u8; 32]), 0);
    }

    fn cost(api: u64, real: u64, approximate: bool) -> SessionListCost {
        SessionListCost {
            api_equivalent_micro_usd: api,
            real_micro_usd: real,
            real_approximate: approximate,
        }
    }

    #[test]
    fn the_displayed_figure_follows_the_choice_and_marks_only_the_real_one() {
        let figure = cost(4_210_000, 3_000_000, true);
        assert_eq!(displayed_cost(&figure, true), (3_000_000, true));
        assert_eq!(displayed_cost(&figure, false), (4_210_000, false));
        let exact = cost(10, 10, false);
        assert_eq!(displayed_cost(&exact, true), (10, false));
    }

    #[test]
    fn a_card_is_unchanged_when_only_the_undisplayed_figure_moves() {
        let before = SessionWatchCard {
            status: Some(SessionStatus::Running),
            awaits_input: false,
            cost: Some(cost(100, 50, false)),
        };
        // The API-equivalent figure moves, but the real figure is shown.
        let after = SessionWatchCard {
            cost: Some(cost(120, 50, false)),
            ..before.clone()
        };
        assert_eq!(displayed_card(&before, true), displayed_card(&after, true));
        assert_ne!(
            displayed_card(&before, false),
            displayed_card(&after, false)
        );
    }

    #[test]
    fn the_summary_fields_that_change_are_named_with_as_of() {
        let table = PriceTable::builtin().expect("table");
        let state = UsageSummaryState::new();
        let earlier = state.summary("s", 1, &table);
        let mut later = earlier.clone();
        later.as_of_ms = 2;
        later.requests = 3;
        let changed = changed_summary_fields(Some(&earlier), &later);
        assert_eq!(changed.get("asOfMs"), Some(&Value::from(2u64)));
        assert_eq!(changed.get("requests"), Some(&Value::from(3u64)));
        assert!(
            changed.get("cost").is_none(),
            "unchanged fields are not sent"
        );
    }

    #[test]
    fn a_new_empty_history_bucket_is_not_a_summary_field_change() {
        let table = PriceTable::builtin().expect("table");
        let state = UsageSummaryState::new();
        let mut earlier = state.summary("s", 1, &table);
        earlier.rate.history.real_micro_usd_per_hour = vec![0, 5];
        let mut later = earlier.clone();
        later.as_of_ms = 60_001;
        later.rate.history.real_micro_usd_per_hour = vec![0, 5, 0];
        let changed = changed_summary_fields(Some(&earlier), &later);
        assert!(changed.get("rate").is_none());
    }
}
