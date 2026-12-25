// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's limit-observation outbox: sink (c)'s delivery to the
//! hub (`specs/Account-Limits-Dashboard.md` AL17 sink (c), "Delivery to the
//! hub (LSM8-D14)").
//!
//! Sink (c) once posted on every response, through the bounded buffer that
//! sink (b), the daemon's loopback, still uses
//! ([`crate::account_limits::IngestBufferSink`]). Against a slow hub that kept
//! the buffer full and dropped the oldest observations. This outbox replaces
//! it for `serve-remote`:
//!
//! - **Coalescing.** [`AccountLimitSink::record`] only coalesces and appends;
//!   it never waits on a post. Per account, window kind, scope and reset
//!   instance (the readings the loss detector,
//!   `ah_credentials::unspent_loss`, groups by reset time within
//!   [`RESET_TOLERANCE_MS`]) the outbox keeps the instance's first reading,
//!   its newest reading and each flip of `limited` (the first limited reading
//!   included). Any other reading is replaced by the newer one while it is
//!   still pending. A reset change starts a new instance, and the old
//!   instance's newest reading is kept beside the new one's first. Two
//!   details keep the detector's reading exact: the newest reading is kept
//!   apart for readings with and without a utilization (the detector's
//!   `u_end` is the last reading *with* one), and when the reset reported
//!   within one instance drifts by more than the tolerance from the last
//!   kept reading, the reading before the drift is kept too, so the delivered
//!   readings still chain into one instance as every reading did.
//! - **Cadence.** One task posts what is pending every
//!   [`LimitOutboxConfig::flush_interval`] (15 s by default), earlier once
//!   [`EARLY_FLUSH_ROWS`] observations or [`POST_BYTES_MAX`] are pending, and
//!   within [`EARLY_FLUSH_SPACING`] of a limited flip, a reset change or a
//!   recorded binding (EWS10); early flushes are at most one per
//!   [`EARLY_FLUSH_SPACING`].
//! - **Posts.** At most [`POST_ROWS_MAX`] observations and [`POST_BYTES_MAX`]
//!   per post, one post in flight, each bounded by [`POST_TIMEOUT`]. A post
//!   that fails or is answered `5xx`, `408` or `429` is retried after the
//!   [`RetryPolicy`] wait (1 s doubling to 30 s); any answered post resets
//!   it. A `409 local_seq_conflict` renumbers the pending set above the hub's
//!   number, as the buffer does.
//! - **Bound and drops.** The pending set is bounded by observations and
//!   bytes ([`OutboxBounds`]). When full, the oldest plain reading is dropped
//!   first, a transition (first, newest-before-a-reset-change, drift or
//!   limited reading) only when no plain one is left, counted by reason.
//! - **Kept across a restart.** The pending set and the next `local_seq` are
//!   kept in [`LIMIT_OBSERVATION_BACKLOG_FILE`] in the state directory
//!   (atomically, mode `0600`, at most every [`SPILL_INTERVAL`] when changed).
//!   The file holds account names: it is never logged. At start the kept set
//!   goes first, in `local_seq` order. [`LimitObservationOutbox::shutdown`]
//!   (the `SIGTERM` drain) flushes once within its bound and keeps the rest.
//!
//! Gaps in `local_seq` (a coalesced reading's number is never sent) are
//! accepted by the hub, which checks only that a batch's numbers increase and
//! that a number it holds names the same observation
//! (`ah_local_db::AccountLimitStore::local_seq_conflict`); a re-post of
//! numbers it committed, with the same observation ids, is a replay it
//! acknowledges.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ah_account_limits::{WindowObservation, WindowStatus};
use ah_credentials::unspent_loss::RESET_TOLERANCE_MS;
use ah_rest_api_contract::{
    ACCOUNT_LIMIT_BINDINGS_MAX_BATCH, ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH,
    AccountLimitObservationUpload, AccountLimitObservationsBatch, batch_member,
};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::outbox_common::{
    FeedClock, RetryPolicy, SPILL_INTERVAL, TokioClock, sleep_for, write_owner_only,
};
use super::state::{OwnerOnlyReadError, read_owner_only_bounded};
use crate::account_limits::{
    AccountLimitSink, BindingOutbox, IngestAnswer, IngestPoster, IngestSnapshot,
    MAX_RENUMBERS_PER_FLUSH, is_permanent_refusal, observation_upload,
};

/// The outbox's file in the state directory.
pub const LIMIT_OBSERVATION_BACKLOG_FILE: &str = "limit-observations-backlog.json";

/// The file's `format`.
pub const LIMIT_OBSERVATION_BACKLOG_FORMAT: &str = "ah-limit-observation-backlog/v1";

/// How often the pending set is posted when nothing asks for an earlier
/// flush (`serve-remote --limit-observation-flush-secs`).
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_secs(15);

/// The shortest flush interval `serve-remote` accepts.
pub const MIN_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

/// Pending observations that start an early flush.
pub const EARLY_FLUSH_ROWS: usize = 200;

/// The latency of an urgent reading (a limited flip, a reset change, a
/// recorded binding), and the least time between two early flushes.
pub const EARLY_FLUSH_SPACING: Duration = Duration::from_secs(2);

/// The most observations one post carries: the hub's batch limit.
pub const POST_ROWS_MAX: usize = ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH;

/// The most JSON one post's observations carry, each counted at its JSON
/// size; pending this much also starts an early flush. The hub reads the body
/// with axum's default limit of 2 MiB
/// (<https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html>).
pub const POST_BYTES_MAX: usize = 1024 * 1024;

/// How long one post may take: one post is one write transaction on the
/// hub, about 1.8 s fixed cost when it is busy, so far more than the 10 s
/// the proxy's other calls get would only cut posts a busy hub commits.
pub const POST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `serve-remote` lets the outbox flush on `SIGTERM` before it keeps
/// the rest in its file.
pub const SHUTDOWN_FLUSH_BOUND: Duration = Duration::from_secs(5);

/// How much the pending set holds at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxBounds {
    /// Observations held at most.
    pub max_items: usize,
    /// Bytes held at most, each observation counted at its JSON size.
    pub max_bytes: usize,
}

impl Default for OutboxBounds {
    /// 20,000 observations and 8 MiB. Coalesced, a proxy serving 33 accounts
    /// keeps about three observations per window instance during an outage,
    /// so this is days of transitions; the byte bound caps the memory and
    /// the file.
    fn default() -> Self {
        Self {
            max_items: 20_000,
            max_bytes: 8 * 1024 * 1024,
        }
    }
}

impl OutboxBounds {
    /// The largest file read at start: twice the byte bound leaves room for
    /// the JSON around the observations; a larger file is not one this
    /// outbox wrote.
    fn max_file_bytes(&self) -> u64 {
        u64::try_from(self.max_bytes.saturating_mul(2)).unwrap_or(u64::MAX)
    }
}

/// How a [`LimitObservationOutbox`] runs.
#[derive(Debug, Clone)]
pub struct LimitOutboxConfig {
    /// The regular flush interval ([`DEFAULT_FLUSH_INTERVAL`]).
    pub flush_interval: Duration,
    /// The waits after failed posts.
    pub retry: RetryPolicy,
    /// The pending set's bounds.
    pub bounds: OutboxBounds,
    /// Where the pending set is kept across a restart (`serve-remote
    /// --state-dir`); `None` keeps it in memory only.
    pub state_dir: Option<PathBuf>,
    /// The proxy host's credentials store, whose binding records (EWS10) go
    /// with the batches; `None` sends none.
    pub binding_store: Option<PathBuf>,
    /// The clock the cadence and the waits run on.
    pub clock: Arc<dyn FeedClock>,
}

impl LimitOutboxConfig {
    /// The default cadence, waits and bounds, no state directory, no binding
    /// store, and tokio's clock.
    pub fn new() -> Self {
        Self {
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            retry: RetryPolicy::default(),
            bounds: OutboxBounds::default(),
            state_dir: None,
            binding_store: None,
            clock: Arc::new(TokioClock::new()),
        }
    }
}

impl Default for LimitOutboxConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a pending observation may be dropped before others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EntryClass {
    /// An instance's newest reading, which a newer one would replace.
    Plain,
    /// A reading the loss detector needs: an instance's first, its newest
    /// before a reset change or a reset drift, a limited flip, or one that
    /// arrived out of order.
    Transition,
}

/// One pending observation.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    class: EntryClass,
    /// The upload, numbered with the entry's `local_seq`.
    observation: AccountLimitObservationUpload,
    /// Its JSON size.
    #[serde(skip)]
    bytes: usize,
}

fn json_size(upload: &AccountLimitObservationUpload) -> usize {
    serde_json::to_vec(upload).map_or(0, |bytes| bytes.len())
}

/// The coalescing key: one window of one account as the hub keys it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WindowKey {
    account_id: String,
    limit_provider: String,
    window_kind: String,
    scope: String,
}

/// One reset instance of a window, by the tolerance with which the loss
/// detector (`unspent_loss::detect_windows`) tells resets apart; `reset_ms` is `None` for the readings that
/// announce no reset after their own time, which the detector does not
/// group (the hub keeps the newest of them as the latest row).
#[derive(Debug)]
struct Instance {
    reset_ms: Option<i64>,
    /// The reset of the newest reading kept for good (a transition): a
    /// reading drifting more than the tolerance from it keeps the one before
    /// it.
    anchor_ms: Option<i64>,
    /// The newest reading's time and `limited`.
    last_at_ms: i64,
    last_limited: bool,
    /// The `local_seq` of the replaceable newest reading, with a utilization
    /// (`[1]`) and without one (`[0]`).
    slots: [Option<i64>; 2],
}

impl Instance {
    fn new(reset_ms: Option<i64>, at_ms: i64, limited: bool) -> Self {
        Self {
            reset_ms,
            anchor_ms: reset_ms,
            last_at_ms: at_ms,
            last_limited: limited,
            slots: [None, None],
        }
    }
}

/// The pending observations in `local_seq` order, and the next number.
#[derive(Debug)]
struct Queue {
    pending: BTreeMap<i64, Entry>,
    bytes: usize,
    next_seq: i64,
    /// Changed since the file was written.
    dirty: bool,
}

impl Queue {
    fn remove(&mut self, seq: i64) -> Option<Entry> {
        let entry = self.pending.remove(&seq)?;
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        self.dirty = true;
        Some(entry)
    }

    fn append(&mut self, class: EntryClass, observation: &WindowObservation) -> i64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let upload = observation_upload(seq, observation);
        let bytes = json_size(&upload);
        self.bytes += bytes;
        self.pending.insert(
            seq,
            Entry {
                class,
                observation: upload,
                bytes,
            },
        );
        self.dirty = true;
        seq
    }

    /// Keep the replaceable readings of `instance` for good; the newest of
    /// them becomes its anchor.
    fn seal(&mut self, instance: &mut Instance) {
        for slot in instance.slots.iter_mut() {
            if let Some(entry) = slot.take().and_then(|seq| self.pending.get_mut(&seq)) {
                entry.class = EntryClass::Transition;
                self.dirty = true;
                if entry.observation.reset_at_ms.is_some() {
                    instance.anchor_ms = entry.observation.reset_at_ms;
                }
            }
        }
    }
}

/// The outbox's state, shared by [`AccountLimitSink::record`] and the task.
#[derive(Debug)]
struct State {
    queue: Queue,
    /// The current-reset instances of each window.
    instances: HashMap<WindowKey, Vec<Instance>>,
    /// The readings of each window that announce no current reset.
    resetless: HashMap<WindowKey, Instance>,
    /// When the oldest urgent change not yet flushed was recorded.
    urgent_since: Option<Duration>,
    /// Dropping since the hub last took a post (the warn-log episode).
    dropping: bool,
}

impl State {
    fn new() -> Self {
        Self {
            queue: Queue {
                pending: BTreeMap::new(),
                bytes: 0,
                next_seq: 1,
                dirty: false,
            },
            instances: HashMap::new(),
            resetless: HashMap::new(),
            urgent_since: None,
            dropping: false,
        }
    }

    /// Coalesce one reading in (see the module documentation). Returns
    /// whether it is urgent (a reset change or a limited flip).
    fn accept(&mut self, observation: &WindowObservation, now: Duration) -> bool {
        let values = &observation.values;
        let key = WindowKey {
            account_id: values.account_id.clone(),
            limit_provider: values.limit_provider.as_str().to_string(),
            window_kind: values.window_kind.as_str().to_string(),
            scope: values.scope.clone(),
        };
        let at_ms = observation.observed_at_raw_ms;
        let limited = values.status == WindowStatus::Limited;
        let utilized = usize::from(values.used_percent.is_some());
        // As the detector: a reading is current when its reset is after it.
        let reset = values.reset_at_ms.filter(|reset| *reset > at_ms);
        let queue = &mut self.queue;

        let instance: &mut Instance = match reset {
            Some(reset) => {
                let instances = self.instances.entry(key).or_default();
                // An instance whose reset passed beyond the tolerance takes
                // no current reading again.
                instances.retain(|instance| {
                    instance.reset_ms.is_some_and(|ms| ms + RESET_TOLERANCE_MS >= at_ms)
                });
                // The first match, as the detector's `instances` finds it.
                let found = instances.iter().position(|instance| {
                    instance.reset_ms.is_some_and(|ms| (ms - reset).abs() <= RESET_TOLERANCE_MS)
                });
                match found {
                    Some(index) => &mut instances[index],
                    None => {
                        // A reset change: each other instance's newest
                        // reading stays, and this one's first.
                        for other in instances.iter_mut() {
                            queue.seal(other);
                        }
                        instances.push(Instance::new(Some(reset), at_ms, limited));
                        queue.append(EntryClass::Transition, observation);
                        self.urgent_since.get_or_insert(now);
                        return true;
                    }
                }
            }
            None => match self.resetless.entry(key) {
                std::collections::hash_map::Entry::Occupied(occupied) => occupied.into_mut(),
                std::collections::hash_map::Entry::Vacant(vacant) => {
                    vacant.insert(Instance::new(None, at_ms, limited));
                    queue.append(EntryClass::Transition, observation);
                    return false;
                }
            },
        };

        if at_ms < instance.last_at_ms {
            // Out of order (concurrent responses): it may be a reading the
            // detector needs, so it is kept, and the instance's state stays
            // that of the newer reading.
            queue.append(EntryClass::Transition, observation);
            return false;
        }
        if let (Some(reset), Some(anchor)) = (reset, instance.anchor_ms) {
            if (reset - anchor).abs() > RESET_TOLERANCE_MS {
                // The reset drifted: the delivered readings must chain into
                // one instance as every reading does, so the newest reading
                // before the drift stays.
                queue.seal(instance);
                instance.anchor_ms = instance.reset_ms;
            }
        }
        let flipped = limited != instance.last_limited;
        instance.last_at_ms = at_ms;
        instance.last_limited = limited;
        if reset.is_some() {
            instance.reset_ms = reset;
        }
        if flipped {
            if reset.is_some() {
                instance.anchor_ms = reset;
            }
            queue.append(EntryClass::Transition, observation);
            self.urgent_since.get_or_insert(now);
            return true;
        }
        if let Some(seq) = instance.slots[utilized].take() {
            queue.remove(seq);
        }
        instance.slots[utilized] = Some(queue.append(EntryClass::Plain, observation));
        false
    }

    fn urgent(&mut self, now: Duration) {
        self.urgent_since.get_or_insert(now);
    }

    /// Drop entries until the bounds hold: the oldest plain one first, the
    /// oldest transition when no plain one is left. Returns `(plain,
    /// transition)` dropped.
    fn enforce(&mut self, bounds: OutboxBounds) -> (u64, u64) {
        let (mut plain, mut transition) = (0u64, 0u64);
        let queue = &mut self.queue;
        while queue.pending.len() > bounds.max_items.max(1) || queue.bytes > bounds.max_bytes {
            let victim = queue
                .pending
                .iter()
                .find(|(_, entry)| entry.class == EntryClass::Plain)
                .or_else(|| queue.pending.iter().next())
                .map(|(seq, entry)| (*seq, entry.class));
            let Some((seq, class)) = victim else {
                break;
            };
            queue.remove(seq);
            match class {
                EntryClass::Plain => plain += 1,
                EntryClass::Transition => transition += 1,
            }
        }
        (plain, transition)
    }

    /// Move every pending observation, and the next number, above
    /// `resume_after_seq` by one offset, keeping their order. The slots move
    /// with them; a slot naming an observation no longer pending is cleared,
    /// so it can never name a moved one.
    fn renumber_above(&mut self, resume_after_seq: i64) -> usize {
        let queue = &mut self.queue;
        let Some(first) = queue.pending.keys().next().copied() else {
            return 0;
        };
        let offset = resume_after_seq.saturating_add(1).saturating_sub(first);
        if offset <= 0 {
            return 0;
        }
        let pending = std::mem::take(&mut queue.pending);
        let moved = pending.len();
        let held: HashSet<i64> = pending.keys().copied().collect();
        queue.pending = pending
            .into_iter()
            .map(|(seq, mut entry)| {
                let seq = seq.saturating_add(offset);
                entry.observation.local_seq = seq;
                (seq, entry)
            })
            .collect();
        queue.next_seq = queue.next_seq.saturating_add(offset);
        queue.dirty = true;
        let shift = |slot: &mut Option<i64>| {
            *slot = slot.filter(|seq| held.contains(seq)).map(|seq| seq + offset);
        };
        for instance in self.instances.values_mut().flatten().chain(self.resetless.values_mut()) {
            instance.slots.iter_mut().for_each(shift);
        }
        moved
    }
}

/// The counters of the outbox.
#[derive(Debug, Default)]
struct Counters {
    dropped_plain: AtomicU64,
    dropped_transition: AtomicU64,
    rejected: AtomicU64,
}

impl Counters {
    fn dropped(&self) -> u64 {
        self.dropped_plain
            .load(Ordering::Relaxed)
            .saturating_add(self.dropped_transition.load(Ordering::Relaxed))
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    counters: Counters,
    bounds: OutboxBounds,
    clock: Arc<dyn FeedClock>,
    /// Something changed: the task looks at the cadence again.
    wake: tokio::sync::Notify,
    /// `shutdown` asked for the drain flush.
    drain: std::sync::atomic::AtomicBool,
    /// The task must stop now, whatever it is doing.
    stop: CancellationToken,
    bindings: Option<BindingOutbox>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves a consistent map (every
        // mutation is a single insert or remove), so the state stays usable.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count_drops(&self, (plain, transition): (u64, u64), state: &mut State) {
        if plain + transition == 0 {
            return;
        }
        let before = self.counters.dropped();
        self.counters.dropped_plain.fetch_add(plain, Ordering::Relaxed);
        self.counters.dropped_transition.fetch_add(transition, Ordering::Relaxed);
        let total = before + plain + transition;
        // The drops whose count reaches a power of two are logged too.
        let crossed_power = (before + 1).next_power_of_two() <= total;
        if !std::mem::replace(&mut state.dropping, true) || crossed_power {
            // Counts only: the observations name accounts and are never
            // logged.
            tracing::warn!(
                dropped_plain = self.counters.dropped_plain.load(Ordering::Relaxed),
                dropped_transition = self.counters.dropped_transition.load(Ordering::Relaxed),
                pending = state.queue.pending.len(),
                max_items = self.bounds.max_items,
                "account limits: the limit-observation outbox is full; dropped the oldest \
                 plain observations first"
            );
        }
    }

    fn bindings_pending(&self) -> bool {
        self.bindings.as_ref().is_some_and(|outbox| {
            outbox
                .pending(1, &HashSet::new())
                .map(|pending| !pending.is_empty())
                .unwrap_or(false)
        })
    }
}

/// Sink (c) of `serve-remote`: the coalescing outbox of the module
/// documentation. [`Self::start`] spawns its task on the current tokio
/// runtime; [`Self::shutdown`] drains and stops it, and dropping the outbox
/// stops it too.
pub struct LimitObservationOutbox {
    shared: Arc<Shared>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl fmt::Debug for LimitObservationOutbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the pending observations: they name accounts.
        f.debug_struct("LimitObservationOutbox")
            .field("snapshot", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl LimitObservationOutbox {
    /// Start the outbox posting through `poster`: load the state
    /// directory's file, if any, and spawn the flush task.
    pub fn start(poster: Arc<dyn IngestPoster>, config: LimitOutboxConfig) -> Arc<Self> {
        let path = config.state_dir.as_ref().map(|dir| dir.join(LIMIT_OBSERVATION_BACKLOG_FILE));
        let mut state = State::new();
        let mut loaded_drops = (0, 0);
        if let Some(path) = &path {
            loaded_drops = load(path, config.bounds, &mut state);
        }
        let loaded = !state.queue.pending.is_empty();
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            counters: Counters::default(),
            bounds: config.bounds,
            clock: config.clock.clone(),
            wake: tokio::sync::Notify::new(),
            drain: std::sync::atomic::AtomicBool::new(false),
            stop: CancellationToken::new(),
            bindings: config.binding_store.clone().map(BindingOutbox::new),
        });
        {
            let mut state = shared.lock();
            shared.count_drops(loaded_drops, &mut state);
            if loaded {
                // The kept set goes first, at once.
                let now = shared.clock.now();
                state.urgent(now);
            }
        }
        let task = Task {
            shared: shared.clone(),
            poster,
            interval: config.flush_interval.max(MIN_FLUSH_INTERVAL),
            retry: config.retry,
            path,
            started: config.clock.now(),
            last_flush: None,
            last_early: None,
            failures: 0,
            retry_at: None,
            written_at: None,
            write_failing: false,
        };
        let handle = tokio::spawn(task.run());
        Arc::new(Self {
            shared,
            task: Mutex::new(Some(handle)),
        })
    }

    /// The counters now ([`IngestSnapshot`]).
    pub fn snapshot(&self) -> IngestSnapshot {
        let counters = &self.shared.counters;
        IngestSnapshot {
            buffered: self.shared.lock().queue.pending.len(),
            capacity: self.shared.bounds.max_items,
            dropped: counters.dropped(),
            rejected: counters.rejected.load(Ordering::Relaxed),
            dropped_plain: counters.dropped_plain.load(Ordering::Relaxed),
            dropped_transition: counters.dropped_transition.load(Ordering::Relaxed),
        }
    }

    /// The observation ids pending, in `local_seq` order (for tests and
    /// diagnostics; they are opaque, never account names).
    pub fn pending_ids(&self) -> Vec<String> {
        self.shared
            .lock()
            .queue
            .pending
            .values()
            .map(|entry| entry.observation.observation_id.clone())
            .collect()
    }

    /// The `SIGTERM` drain: flush once, for at most `bound`, then stop the
    /// task and keep what is still pending in the file.
    pub async fn shutdown(&self, bound: Duration) {
        let handle = self.task.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(mut handle) = handle else {
            return;
        };
        self.shared.drain.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
        tokio::select! {
            _ = &mut handle => return,
            () = self.shared.clock.sleep(bound) => {}
        }
        // Past the bound: the task drops its post, writes the file and ends.
        self.shared.stop.cancel();
        let _ = handle.await;
    }
}

impl Drop for LimitObservationOutbox {
    fn drop(&mut self) {
        self.shared.stop.cancel();
    }
}

impl AccountLimitSink for LimitObservationOutbox {
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>> {
        let shared = &self.shared;
        let now = shared.clock.now();
        {
            let mut state = shared.lock();
            for observation in &observations {
                state.accept(observation, now);
            }
            let dropped = state.enforce(shared.bounds);
            shared.count_drops(dropped, &mut state);
        }
        shared.wake.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn ingest_snapshot(&self) -> Option<IngestSnapshot> {
        Some(self.snapshot())
    }

    fn bindings_recorded(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        let shared = &self.shared;
        let result = match &shared.bindings {
            Some(outbox) => outbox.mark_stale().map(|()| {
                let now = shared.clock.now();
                shared.lock().urgent(now);
                shared.wake.notify_one();
            }),
            None => Ok(()),
        };
        Box::pin(async move { result })
    }
}

/// The file as written.
#[derive(Serialize)]
struct FileOut<'a> {
    format: &'a str,
    next_seq: i64,
    entries: Vec<&'a Entry>,
}

/// The file as read: each entry parsed on its own, so a malformed one costs
/// only itself.
#[derive(Deserialize)]
struct FileIn {
    format: String,
    next_seq: i64,
    entries: Vec<serde_json::Value>,
}

/// Load the file at `path` into `state` (bounded by `bounds`). Returns the
/// drops the bound made. Never logs the content.
fn load(path: &std::path::Path, bounds: OutboxBounds, state: &mut State) -> (u64, u64) {
    let text = match read_owner_only_bounded(path, bounds.max_file_bytes()) {
        Ok(text) => text,
        Err(OwnerOnlyReadError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return (0, 0);
        }
        Err(OwnerOnlyReadError::Io { action, source }) => {
            tracing::warn!(
                path = %path.display(),
                error = %format!("{action}: {source}"),
                "cannot read the limit-observation backlog file; starting without it"
            );
            return (0, 0);
        }
        Err(OwnerOnlyReadError::Permissions { mode }) => {
            tracing::warn!(
                path = %path.display(),
                mode = %format!("{mode:03o}"),
                "the limit-observation backlog file is owned by another user or accessible to \
                 others; starting without it"
            );
            return (0, 0);
        }
    };
    let file = match serde_json::from_str::<FileIn>(&text) {
        Ok(file) if file.format == LIMIT_OBSERVATION_BACKLOG_FORMAT => file,
        Ok(_) | Err(_) => {
            tracing::warn!(
                path = %path.display(),
                "the limit-observation backlog file is not one this proxy writes; starting \
                 without it"
            );
            return (0, 0);
        }
    };
    let mut malformed = 0usize;
    for value in file.entries {
        match serde_json::from_value::<Entry>(value) {
            Ok(mut entry) => {
                entry.bytes = json_size(&entry.observation);
                let seq = entry.observation.local_seq;
                if seq < 1 || state.queue.pending.contains_key(&seq) {
                    malformed += 1;
                    continue;
                }
                state.queue.bytes += entry.bytes;
                state.queue.pending.insert(seq, entry);
            }
            Err(_) => malformed += 1,
        }
    }
    if malformed > 0 {
        tracing::warn!(
            path = %path.display(),
            malformed,
            "skipped unusable entries of the limit-observation backlog file"
        );
    }
    let last = state.queue.pending.keys().next_back().copied().unwrap_or(0);
    state.queue.next_seq = file.next_seq.max(last + 1).max(1);
    state.enforce(bounds)
}

/// The flush task.
struct Task {
    shared: Arc<Shared>,
    poster: Arc<dyn IngestPoster>,
    interval: Duration,
    retry: RetryPolicy,
    path: Option<PathBuf>,
    started: Duration,
    last_flush: Option<Duration>,
    last_early: Option<Duration>,
    failures: u32,
    retry_at: Option<Duration>,
    written_at: Option<Duration>,
    write_failing: bool,
}

/// How one post ended, for the flush loop.
enum Posted {
    /// Answered: go on with the next batch.
    Next,
    /// Failed or to be retried later: end the flush.
    Failed,
    /// The outbox is stopping.
    Stopped,
}

impl Task {
    async fn run(mut self) {
        if self.shared.bindings_pending() {
            // A restarted host sends its store's records once more (EWS10).
            let now = self.shared.clock.now();
            self.shared.lock().urgent(now);
        }
        loop {
            if self.shared.stop.is_cancelled() {
                break;
            }
            if self.shared.drain.load(Ordering::SeqCst) {
                // The drain flush ignores the cadence and the wait.
                self.flush(false).await;
                break;
            }
            let now = self.shared.clock.now();
            let (due, early) = self.due(now);
            if due.is_some_and(|due| due <= now) {
                self.flush(early).await;
                self.write_if_due().await;
                continue;
            }
            let flush_wait = due.map(|due| due.saturating_sub(now));
            let file_wait = self.file_due().map(|due| due.saturating_sub(now));
            let clock = self.shared.clock.clone();
            tokio::select! {
                () = self.shared.wake.notified() => {}
                () = sleep_for(clock.as_ref(), flush_wait) => {}
                () = sleep_for(clock.as_ref(), file_wait) => self.write_if_due().await,
                () = self.shared.stop.cancelled() => break,
            }
        }
        // Keep what is pending (and the next number) for the next start.
        self.write_file().await;
    }

    /// When the next flush is due, if anything is to be sent, and whether it
    /// is an early one.
    fn due(&self, now: Duration) -> (Option<Duration>, bool) {
        let (has_rows, size_trigger, urgent_since) = {
            let state = self.shared.lock();
            (
                !state.queue.pending.is_empty(),
                state.queue.pending.len() >= EARLY_FLUSH_ROWS
                    || state.queue.bytes >= POST_BYTES_MAX,
                state.urgent_since,
            )
        };
        if !has_rows && urgent_since.is_none() && !self.shared.bindings_pending() {
            return (None, false);
        }
        if let Some(at) = self.retry_at {
            // After a failed post the next one goes when its wait ends,
            // whatever the cadence says.
            return (Some(at), false);
        }
        let regular = self.last_flush.unwrap_or(self.started) + self.interval;
        let trigger = match (urgent_since, size_trigger) {
            (Some(since), _) => Some(since),
            (None, true) => Some(now),
            (None, false) => None,
        };
        let early = trigger.map(|at| match self.last_early {
            Some(last) => at.max(last + EARLY_FLUSH_SPACING),
            None => at,
        });
        // A flush that serves a trigger, even when the regular tick comes
        // first, is the one the spacing counts from: otherwise an overdue
        // tick would let the next urgent change post at once again.
        let due = early.map_or(regular, |early| early.min(regular));
        (Some(due), early.is_some())
    }

    /// Post the pending set (as it is when the flush starts) and the
    /// unacknowledged bindings, oldest first, in batches; stop at the first
    /// failure.
    async fn flush(&mut self, early: bool) {
        let start = self.shared.clock.now();
        self.last_flush = Some(start);
        if early {
            self.last_early = Some(start);
        }
        let through = {
            let mut state = self.shared.lock();
            state.urgent_since = None;
            state.queue.next_seq - 1
        };
        let mut renumbered = 0;
        let mut bindings_sent = HashSet::new();
        // Once a fetch returns less than a full batch, every binding pending
        // when the flush reached it has been taken: one recorded since waits
        // for the next flush, so a burst of bindings costs one early post per
        // [`EARLY_FLUSH_SPACING`], not one post per binding.
        let mut bindings_done = false;
        loop {
            let observations: Vec<AccountLimitObservationUpload> = {
                let state = self.shared.lock();
                let mut bytes = 0usize;
                state
                    .queue
                    .pending
                    .range(..=through)
                    .take_while(|(_, entry)| {
                        bytes += entry.bytes;
                        bytes <= POST_BYTES_MAX || bytes == entry.bytes
                    })
                    .take(POST_ROWS_MAX)
                    .map(|(_, entry)| entry.observation.clone())
                    .collect()
            };
            let bindings = match self.shared.bindings.as_ref().filter(|_| !bindings_done) {
                Some(outbox) => outbox
                    .pending(ACCOUNT_LIMIT_BINDINGS_MAX_BATCH, &bindings_sent)
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            if bindings.len() < ACCOUNT_LIMIT_BINDINGS_MAX_BATCH {
                bindings_done = true;
            }
            if observations.is_empty() && bindings.is_empty() {
                return;
            }
            let body = AccountLimitObservationsBatch {
                sent_at_ms: crate::account_limits::unix_now_ms(),
                observations,
                // This sink keeps no latest rows, so it refreshes none (AL16).
                refreshed: Vec::new(),
                // A proxy reports windows only (milestone AL39).
                facts: Vec::new(),
                roster: None,
                device_status: None,
                bindings,
            };
            match self.post(&body, &mut renumbered, &mut bindings_sent).await {
                Posted::Next => {}
                Posted::Failed | Posted::Stopped => return,
            }
        }
    }

    /// Post one batch and settle its answer.
    async fn post(
        &mut self,
        body: &AccountLimitObservationsBatch,
        renumbered: &mut usize,
        bindings_sent: &mut HashSet<String>,
    ) -> Posted {
        let clock = self.shared.clock.clone();
        let answer = tokio::select! {
            answer = self.poster.post(body) => answer,
            () = clock.sleep(POST_TIMEOUT) => Err(anyhow::anyhow!("the post took over {POST_TIMEOUT:?}")),
            () = self.shared.stop.cancelled() => return Posted::Stopped,
        };
        let seqs: Vec<i64> = body.observations.iter().map(|upload| upload.local_seq).collect();
        let last_seq = seqs.last().copied();
        match answer {
            Ok(IngestAnswer::Acked(ack)) => {
                if last_seq.is_some_and(|last| ack.acked_through_seq < last) {
                    tracing::warn!(
                        acked = ack.acked_through_seq,
                        last = last_seq,
                        "account limits: the hub acknowledged only part of a batch; posting it \
                         again after a wait"
                    );
                    return self.failed();
                }
                {
                    let mut state = self.shared.lock();
                    for seq in &seqs {
                        state.queue.remove(*seq);
                    }
                    state.dropping = false;
                }
                self.answered();
                bindings_sent.extend(body.bindings.iter().map(|b| b.account_id.clone()));
                if let Some(outbox) =
                    self.shared.bindings.as_ref().filter(|_| !body.bindings.is_empty())
                {
                    if ack.accepted.iter().any(|member| member == batch_member::BINDINGS) {
                        let _ = outbox.settle(&body.bindings);
                    } else {
                        tracing::debug!(
                            bindings = body.bindings.len(),
                            "account limits: the hub did not acknowledge the bindings (a hub \
                             older than EWS10); kept for the next flush"
                        );
                    }
                }
                Posted::Next
            }
            Ok(IngestAnswer::SequenceTaken { resume_after_seq })
                if *renumbered < MAX_RENUMBERS_PER_FLUSH =>
            {
                *renumbered += 1;
                let moved = self.shared.lock().renumber_above(resume_after_seq);
                self.answered();
                tracing::debug!(
                    resume_after_seq,
                    moved,
                    "account limits: the hub holds other observations under this outbox's \
                     numbers; renumbered the pending set above them"
                );
                Posted::Next
            }
            Ok(IngestAnswer::SequenceTaken { .. }) => {
                tracing::warn!(
                    "account limits: the hub still refuses this outbox's numbers after \
                     renumbering; posting again after a wait"
                );
                self.failed()
            }
            Ok(IngestAnswer::Status(status)) if is_permanent_refusal(status) => {
                bindings_sent.extend(body.bindings.iter().map(|b| b.account_id.clone()));
                if let Some(outbox) = &self.shared.bindings {
                    let _ = outbox.settle(&body.bindings);
                }
                let removed = {
                    let mut state = self.shared.lock();
                    seqs.iter().filter(|seq| state.queue.remove(**seq).is_some()).count() as u64
                };
                let total = self
                    .shared
                    .counters
                    .rejected
                    .fetch_add(removed, Ordering::Relaxed)
                    .saturating_add(removed);
                self.answered();
                tracing::debug!(
                    status,
                    removed,
                    total,
                    "account limits: the hub refused a batch for good; dropped it"
                );
                Posted::Next
            }
            Ok(IngestAnswer::Status(status)) => {
                tracing::debug!(
                    status,
                    "account limits: the hub answered a batch with a transient status"
                );
                self.failed()
            }
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "account limits: a post to the hub failed");
                self.failed()
            }
        }
    }

    fn answered(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }

    fn failed(&mut self) -> Posted {
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(self.shared.clock.now() + self.retry.backoff(self.failures));
        Posted::Failed
    }

    /// When the file is due: changed, and at most every [`SPILL_INTERVAL`].
    fn file_due(&self) -> Option<Duration> {
        self.path.as_ref()?;
        self.shared
            .lock()
            .queue
            .dirty
            .then(|| self.written_at.map_or(Duration::ZERO, |at| at + SPILL_INTERVAL))
    }

    async fn write_if_due(&mut self) {
        let now = self.shared.clock.now();
        if self.file_due().is_some_and(|due| due <= now) {
            self.write_file().await;
        }
    }

    /// Write the file now: the pending set and the next number.
    async fn write_file(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let encoded = {
            let mut state = self.shared.lock();
            state.queue.dirty = false;
            serde_json::to_vec(&FileOut {
                format: LIMIT_OBSERVATION_BACKLOG_FORMAT,
                next_seq: state.queue.next_seq,
                entries: state.queue.pending.values().collect(),
            })
        };
        self.written_at = Some(self.shared.clock.now());
        let written = match encoded {
            Ok(bytes) => write_owner_only(&path, bytes).await,
            Err(error) => Err(format!("cannot encode it: {error}")),
        };
        match written {
            Ok(()) => {
                if std::mem::replace(&mut self.write_failing, false) {
                    tracing::info!(
                        path = %path.display(),
                        "the limit-observation backlog file is written again"
                    );
                }
            }
            Err(error) => {
                self.shared.lock().queue.dirty = true;
                if !std::mem::replace(&mut self.write_failing, true) {
                    tracing::warn!(
                        path = %path.display(),
                        error,
                        "cannot write the limit-observation backlog file; a restart now loses \
                         what the outbox holds"
                    );
                }
            }
        }
    }
}
