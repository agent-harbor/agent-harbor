// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 — daemon-side AHR upstream uploader.
//!
//! When the daemon is configured with `--remote-server <url>`, every
//! frame written to a per-session local `events.ahr` is also enqueued
//! here for upload to the remote `ah serve`. A dedicated background task
//! per session batches frames and POSTs them to
//! `/api/v1/sessions/{id}/recording/append`. Successful acks are
//! persisted to a sidecar `<events.ahr>.uploaded` JSON marker so the
//! daemon can resume from the last acknowledged offset on restart.
//!
//! Backoff: network/5xx errors retry with `1s, 2s, 5s, 10s, 30s, 60s`
//! (capped), without a limit.
//!
//! Refusals (FHA-M5, plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`):
//! `401`, `403` and `404` are what a hub answers for a while after a cutover
//! that has not yet brought over the API key or the session row the upload
//! names, so they are retried with the same backoff for the cutover window
//! ([`DEFAULT_CUTOVER_BUFFER`], `[hub] cutover-buffer`), each retry logged at
//! warn level with the session and the status. A refusal that outlasts the
//! window, any other `4xx` (`400`, `413`, `422`, ...: the request itself is
//! wrong) and a credential that cannot be had at all stop the session's upload
//! for good, visibly (the classification and the marker are shared with the
//! `[servers.<name>]` upload path, [`crate::upload_refusal`]): an error log, and an [`UploadStopped`] marker beside the
//! session's recording (`<events.ahr>.upload-stopped`, [`upload_stopped`]) for
//! whatever shows the session's state. The frames stay in `events.ahr`.
//! During the shutdown flush ([`AhrUploader::flush_all_for_shutdown`]) a
//! refusal ends the upload at once, the same visible way: that flush has a
//! short deadline of its own, and retrying would hold a finished session's
//! result past it (Self-Hosted-Fleet M4).
//!
//! The upload spool (FHA-M5, [`crate::upload_spool`]): every frame is
//! appended to the session's spool (`<recordings>/<session>/events.ahr.upload.<n>`)
//! before it is queued, so the queue in memory is bounded
//! ([`SpoolConfig::max_pending_frames`], [`SpoolConfig::max_pending_bytes`]):
//! past the bound the frames wait in the spool only and are read back, in
//! order, as the queue drains. A daemon that starts with an unacknowledged
//! tail in a session's spool sends it ([`AhrUploader::resume_spooled_sessions`],
//! and whenever a session's state is first loaded), and a segment whose frames
//! are all acknowledged is deleted. A stopped upload keeps its spool, and the
//! upload-stopped marker names it. A session under a third-party grant has no
//! spool: its frames carry its events in full, which that session may not keep
//! on disk, so its queue stays in memory, under the same bound, and past it
//! the newest frames are dropped as below (with no `error` about a spool,
//! since it has none by design). When a spool
//! cannot be written (a full disk, [`SpoolConfig::max_spool_bytes`]) the
//! session's upload goes on from memory, logged at `error` once, and nothing
//! is lost while the daemon runs, but a restart before the hub acknowledges
//! the rest loses it. Memory stays bounded then too: while frames still wait
//! in the spool, or the queue is at its bound, a frame the spool cannot take
//! is dropped (the newest go, never the queued ones). Each run of drops is
//! logged at `warn` when it starts and at `error` when it ends, with its count
//! and first and last sequence numbers, and the running count and the dropped
//! ranges are kept in `<events.ahr>.upload-dropped` ([`upload_dropped`]). A
//! batch never spans a dropped number, since the hub numbers a batch's frames
//! from its last one and refuses a batch whose events disagree; a hub that
//! records gaps (`ah_hub_recording_seq_gaps_total`) then sees the jump.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest,
};
use ah_rest_client::{RestClient, auth::AuthConfig};

fn auth_from_env() -> AuthConfig {
    if let Ok(token) = ah_proc_contain::server_secrets::var("AH_REST_TOKEN") {
        if !token.is_empty() {
            return AuthConfig::with_api_key(token);
        }
    }
    if let Ok(token) = ah_proc_contain::server_secrets::var("AH_REST_BEARER") {
        if !token.is_empty() {
            return AuthConfig::with_bearer(token);
        }
    }
    AuthConfig::default()
}
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

const DEFAULT_BATCH_SIZE: usize = 32;

pub use crate::upload_refusal::{DEFAULT_CUTOVER_BUFFER, UploadStopped, upload_stopped};
use crate::upload_refusal::{Failure, RefusalStreak, Refused, classify_failure};
pub use crate::upload_spool::SpoolConfig;
use crate::upload_spool::UploadSpool;

/// How long a woken driver lingers before it flushes, to gather more frames
/// (`AhrUploader::with_batch_params`). None by default: a frame queued to an
/// idle uploader is sent at once, and frames that arrive while a send is in
/// flight go together in the next one (HHP-M5; this was a 250 ms sleep before
/// every flush, 0-250 ms on every live event).
const DEFAULT_BATCH_INTERVAL: Duration = Duration::ZERO;

/// Persisted sidecar marker recording the highest sequence number that
/// the upstream server has acknowledged for the session.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct UploadedMarker {
    acknowledged_seq: u64,
}

/// A single frame to upload: the raw record bytes (without the
/// length-prefix), and the producer-assigned monotonic seq. The uploader
/// concatenates these into the wire format on flush.
#[derive(Clone)]
pub struct EncodedFrame {
    pub seq: u64,
    pub record_bytes: Vec<u8>,
}

impl EncodedFrame {
    pub fn from_record(seq: u64, record: &Record) -> std::io::Result<Self> {
        let mut buf = Vec::new();
        record.write_to(&mut buf)?;
        Ok(Self {
            seq,
            record_bytes: buf,
        })
    }
}

struct SessionUploadState {
    pending: VecDeque<EncodedFrame>,
    /// The first frame that waits in the spool only (the queue was at its
    /// bound, or a daemon start found an unacknowledged tail); `None` when
    /// every unacknowledged frame is in `pending`.
    spilled_from: Option<u64>,
    /// The highest sequence number queued, spilled or acknowledged: a frame
    /// at or below it is not queued again.
    observed_through: u64,
    /// The frames dropped because neither the spool nor the queue could take
    /// them (see the module documentation), as recorded in
    /// `<events.ahr>.upload-dropped`.
    dropped: UploadDropped,
    /// The current run of drops: its first and last sequence numbers and its
    /// count.
    drop_run: Option<(u64, u64, u64)>,
    /// The frames, and bytes, of the append in flight: out of `pending` while
    /// it is sent, back in it if the hub does not take them, so they count
    /// against the bound.
    in_flight: (usize, usize),
    acknowledged_seq: u64,
    backoff_step: usize,
    aborted: bool,
    /// The current run of `401`/`403`/`404` answers; ended by any accepted
    /// append.
    refusal: RefusalStreak,
    /// An append of this daemon's has been accepted, and any
    /// `<events.ahr>.upload-stopped` marker an earlier daemon left was
    /// removed then: the upload has resumed.
    resumed: bool,
    upload_task: Option<JoinHandle<()>>,
    /// Wakes the session's driver when frames are queued: one driver per
    /// session, so `notify_one` keeps the wake for a driver that is not
    /// waiting yet.
    wake: Arc<tokio::sync::Notify>,
    /// Path to the sidecar `<events.ahr>.uploaded` file for this session.
    marker_path: PathBuf,
}

/// The frames of a session the uploader dropped because neither its spool
/// nor its queue could take them: `<events.ahr>.upload-dropped`. The hub
/// never received them.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadDropped {
    /// How many frames were dropped, in all.
    pub dropped_frames: u64,
    /// The dropped sequence numbers, as inclusive ranges in order.
    pub ranges: Vec<[u64; 2]>,
    /// More ranges were dropped than are listed ([`MAX_DROPPED_RANGES`]).
    #[serde(default)]
    pub ranges_truncated: bool,
    /// When the last frame was dropped (RFC 3339).
    #[serde(default)]
    pub last_dropped_at: String,
}

/// The most ranges `<events.ahr>.upload-dropped` lists.
pub const MAX_DROPPED_RANGES: usize = 256;

impl UploadDropped {
    fn add(&mut self, seq: u64) {
        self.dropped_frames += 1;
        if let Some(last) = self.ranges.last_mut().filter(|last| last[1] + 1 == seq) {
            last[1] = seq;
        } else if self.ranges.len() >= MAX_DROPPED_RANGES {
            self.ranges_truncated = true;
        } else {
            self.ranges.push([seq, seq]);
        }
        self.last_dropped_at = chrono::Utc::now().to_rfc3339();
    }
}

fn dropped_path_for(recordings_dir: &std::path::Path, session_id: &str) -> PathBuf {
    let events = recordings_dir.join(session_id).join("events.ahr");
    let mut s = events.into_os_string();
    s.push(".upload-dropped");
    PathBuf::from(s)
}

/// The frames of `session_id` the uploader dropped, if it dropped any
/// (`<events.ahr>.upload-dropped`; see the module documentation).
pub fn upload_dropped(recordings_dir: &std::path::Path, session_id: &str) -> Option<UploadDropped> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return None;
    }
    let raw = std::fs::read_to_string(dropped_path_for(recordings_dir, session_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Take a batch of at most `max` frames from the front of `pending`, ending
/// before the first gap in their sequence numbers: the hub numbers a batch's
/// frames from its last one, so one batch must hold consecutive numbers.
fn take_batch(pending: &mut VecDeque<EncodedFrame>, max: usize) -> Vec<EncodedFrame> {
    let mut batch: Vec<EncodedFrame> = Vec::with_capacity(max.min(pending.len()));
    while batch.len() < max {
        let Some(next) = pending.front() else { break };
        if batch.last().is_some_and(|last| next.seq != last.seq + 1) {
            break;
        }
        batch.push(pending.pop_front().expect("front exists"));
    }
    batch
}

/// A session's spool, as the uploader holds it.
struct SessionSpool {
    /// `None` when it could not be opened.
    spool: Option<UploadSpool>,
    /// An append failed: the session's frames are no longer spooled.
    broken: bool,
}

/// The spool this process may keep: none for a session under a third-party
/// grant, whose upload frames carry its events in full while its own
/// recording keeps only digests (`ah_rest_server::ahr_events`, TPWI M29).
fn default_spool() -> Option<SpoolConfig> {
    match ah_config_types::session_trust::SessionTrustClass::from_env() {
        ah_config_types::session_trust::SessionTrustClass::TrustedLocal(_) => {
            Some(SpoolConfig::default())
        }
        ah_config_types::session_trust::SessionTrustClass::ThirdPartyNoStore(_) => None,
    }
}

fn frames_bytes(frames: &VecDeque<EncodedFrame>) -> usize {
    frames.iter().map(|frame| frame.record_bytes.len()).sum()
}

/// AHR upstream uploader.
///
/// Cheap to clone: state is held inside `Arc<AsyncMutex<...>>`.
#[derive(Clone)]
pub struct AhrUploader {
    inner: Arc<UploaderInner>,
}

struct UploaderInner {
    client: RestClient,
    recordings_dir: PathBuf,
    state: AsyncMutex<HashMap<String, SessionUploadState>>,
    /// Per-session producer channels. The producer side
    /// (`enqueue`) does a synchronous `send` here; a dedicated ingest
    /// task drains in FIFO order into `state[session].pending`. This is
    /// what guarantees frames sit in `pending` in producer-call order
    /// even when many tokio worker threads dispatch concurrently.
    /// Each frame goes with whether it reached the session's spool.
    senders: std::sync::Mutex<HashMap<String, mpsc::UnboundedSender<(EncodedFrame, bool)>>>,
    /// How sessions are spooled; `None`: not at all (a session under a
    /// third-party grant; see the module documentation).
    spool: Option<SpoolConfig>,
    /// The most frames, and bytes, a session's queue holds in memory: from
    /// the spool's configuration, and the same when there is no spool (a
    /// session under a third-party grant), so no outage grows a queue without
    /// limit.
    queue_bound: (usize, usize),
    /// Each session's open spool.
    spools: std::sync::Mutex<HashMap<String, SessionSpool>>,
    /// Set by [`AhrUploader::stop`]: nothing more is queued or sent.
    stopped: std::sync::atomic::AtomicBool,
    batch_size: usize,
    /// The linger before a flush ([`DEFAULT_BATCH_INTERVAL`]).
    batch_interval: Duration,
    /// How long refusals are retried ([`DEFAULT_CUTOVER_BUFFER`]).
    cutover_buffer: Duration,
    /// Set by [`AhrUploader::flush_all_for_shutdown`]: a refusal then ends the
    /// session's upload at once instead of being retried for the cutover
    /// window, because the shutdown flush has a short deadline of its own and
    /// retrying would hold a finished session's result past it
    /// (Self-Hosted-Fleet M4, `tests/uploader_flush_block.rs`).
    shutting_down: std::sync::atomic::AtomicBool,
}

impl AhrUploader {
    /// Build an uploader pointed at the given remote `ah serve`. Auth is
    /// taken from `AH_REST_TOKEN`/etc env vars via `AuthConfig::from_env`,
    /// or an unauthenticated config when nothing is set.
    pub fn new(remote_url: &str, recordings_dir: PathBuf) -> Result<Self> {
        let auth = auth_from_env();
        let client = RestClient::from_url(remote_url, auth)?;
        Ok(Self::with_client(client, recordings_dir))
    }

    /// Build an uploader that authenticates with a renewable credential: an
    /// enrolled executor's recording-upload token (Self-Hosted-Fleet.md §3.5).
    ///
    /// `initial` is presented first (the environment's credential when
    /// `None`); a `401` asks `renewal` for a fresh one and retries once
    /// ([`RestClient::with_credential_renewal`]). A refused renewal is
    /// terminal for the session's upload, like any other refusal.
    pub fn new_with_renewal(
        remote_url: &str,
        recordings_dir: PathBuf,
        initial: Option<ah_rest_client::AuthMethod>,
        renewal: Arc<dyn ah_rest_client::CredentialRenewal>,
    ) -> Result<Self> {
        let auth = match initial {
            Some(method) => AuthConfig {
                method,
                ..AuthConfig::default()
            },
            None => auth_from_env(),
        };
        let client = RestClient::from_url(remote_url, auth)?.with_credential_renewal(renewal);
        Ok(Self::with_client(client, recordings_dir))
    }

    pub fn with_client(client: RestClient, recordings_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(UploaderInner {
                client,
                recordings_dir,
                state: AsyncMutex::new(HashMap::new()),
                senders: std::sync::Mutex::new(HashMap::new()),
                spool: default_spool(),
                queue_bound: {
                    let config = SpoolConfig::default();
                    (config.max_pending_frames, config.max_pending_bytes)
                },
                spools: std::sync::Mutex::new(HashMap::new()),
                stopped: std::sync::atomic::AtomicBool::new(false),
                batch_size: DEFAULT_BATCH_SIZE,
                batch_interval: DEFAULT_BATCH_INTERVAL,
                cutover_buffer: DEFAULT_CUTOVER_BUFFER,
                shutting_down: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// Apply one of the builder settings below. They belong to the
    /// uploader's construction: once it is shared (a clone given to a caller,
    /// a driver or an ingest task) they can no longer change, and a setting
    /// given then is a bug, never silently ignored: it fails a debug build
    /// and is logged at `warn` in a release one.
    fn configure(mut self, setting: &'static str, apply: impl FnOnce(&mut UploaderInner)) -> Self {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => apply(inner),
            None => {
                debug_assert!(
                    false,
                    "AhrUploader::{setting} given after the uploader was shared"
                );
                warn!(
                    setting,
                    "uploader: a setting given after the uploader was shared is ignored"
                );
            }
        }
        self
    }

    /// How long `401`, `403` and `404` answers are retried before a session's
    /// upload stops (`[hub] cutover-buffer`; [`DEFAULT_CUTOVER_BUFFER`]).
    pub fn with_cutover_buffer(self, window: Duration) -> Self {
        self.configure("with_cutover_buffer", |inner| inner.cutover_buffer = window)
    }

    /// How sessions are spooled, and (when `Some`) the queue's bound from the
    /// same configuration. `None` keeps every session's queue in memory only,
    /// as for a session under a third-party grant, still under the bound
    /// ([`Self::with_queue_bound`]); the default is chosen by
    /// [`default_spool`].
    pub fn with_spool(self, spool: Option<SpoolConfig>) -> Self {
        self.configure("with_spool", |inner| {
            if let Some(config) = &spool {
                inner.queue_bound = (config.max_pending_frames, config.max_pending_bytes);
            }
            inner.spool = spool;
        })
    }

    /// The most frames and bytes a session's queue holds in memory, whether
    /// or not the session is spooled ([`SpoolConfig::max_pending_frames`],
    /// [`SpoolConfig::max_pending_bytes`] by default).
    pub fn with_queue_bound(self, frames: usize, bytes: usize) -> Self {
        self.configure("with_queue_bound", |inner| {
            inner.queue_bound = (frames, bytes)
        })
    }

    /// Test/dev helper: override the batch knobs: at most `size` frames per
    /// append, and `interval` of linger before each flush (none by default).
    pub fn with_batch_params(self, size: usize, interval: Duration) -> Self {
        self.configure("with_batch_params", |inner| {
            inner.batch_size = size;
            inner.batch_interval = interval;
        })
    }

    /// Enqueue an encoded frame for the given session.
    ///
    /// FIFO invariant: this is a synchronous, non-blocking send into a
    /// per-session unbounded channel. A dedicated ingest task drains the
    /// channel and pushes into `state[session].pending` in receive
    /// order. Because `mpsc::UnboundedSender::send` preserves the order
    /// in which the producer thread calls it, frames land in `pending`
    /// in the same order producers called `enqueue` — even under a
    /// multi-threaded tokio runtime.
    pub fn enqueue(&self, session_id: &str, frame: EncodedFrame) {
        if self.inner.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut senders = match self.inner.senders.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let tx = senders.entry(session_id.to_string()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel::<(EncodedFrame, bool)>();
            self.spawn_ingest(session_id.to_string(), rx);
            tx
        });
        // Spooled under the same lock as the send, so the spool holds the
        // frames in the order the channel does.
        let spooled = self.spool_frame(session_id, &frame);
        // Unbounded channel: send is non-blocking; only fails if the
        // ingest task has dropped its receiver, which we treat as
        // "session aborted" — silently drop.
        let _ = tx.send((frame, spooled));
    }

    /// Run `f` on `session_id`'s spool, opening it first if need be; `None`
    /// when sessions are not spooled or this one's spool cannot be used.
    fn with_session_spool<R>(
        &self,
        session_id: &str,
        f: impl FnOnce(&mut UploadSpool, &SpoolConfig) -> R,
    ) -> Option<R> {
        let config = self.inner.spool.as_ref()?;
        if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
            return None;
        }
        let mut spools = match self.inner.spools.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let slot = spools.entry(session_id.to_string()).or_insert_with(|| {
            let dir = self.inner.recordings_dir.join(session_id);
            match UploadSpool::open(&dir, config) {
                Ok(spool) => SessionSpool {
                    spool: Some(spool),
                    broken: false,
                },
                Err(err) => {
                    tracing::error!(
                        session_id,
                        error = %err,
                        "uploader: the session's upload spool cannot be opened; its upload goes on from memory"
                    );
                    SessionSpool {
                        spool: None,
                        broken: true,
                    }
                }
            }
        });
        let spool = slot.spool.as_mut()?;
        Some(f(spool, config))
    }

    /// Append `frame` to the session's spool. False when it is not spooled:
    /// sessions are not spooled, or the spool cannot be written (logged at
    /// `error` once per session; see the module documentation).
    fn spool_frame(&self, session_id: &str, frame: &EncodedFrame) -> bool {
        let broken = {
            let spools = match self.inner.spools.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            spools.get(session_id).is_some_and(|slot| slot.broken)
        };
        if broken {
            return false;
        }
        let appended = self.with_session_spool(session_id, |spool, config| {
            (spool.append(frame, config), spool.total_bytes())
        });
        match appended {
            None => false,
            Some((Ok(passed), total_bytes)) => {
                if let Some(passed) = passed {
                    warn!(
                        session_id,
                        spool_bytes = total_bytes,
                        passed_bytes = passed,
                        "uploader: the session's upload spool keeps growing while the hub does not acknowledge it"
                    );
                }
                true
            }
            Some((Err(err), total_bytes)) => {
                tracing::error!(
                    session_id,
                    spool_bytes = total_bytes,
                    error = %err,
                    "uploader: the session's upload spool cannot be written; its upload goes on from memory, and a daemon restart before the hub acknowledges it loses the frames not yet sent"
                );
                let mut spools = match self.inner.spools.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some(slot) = spools.get_mut(session_id) {
                    slot.broken = true;
                }
                false
            }
        }
    }

    /// A session's state as it is first loaded: the acknowledged boundary
    /// from the `.uploaded` marker, and, when the spool held frames past it
    /// when this process opened it (a tail an earlier daemon did not get
    /// acknowledged), those frames to be read back from the spool. Frames
    /// this process appended before the state was loaded (`enqueue` spools
    /// synchronously, the ingest loads the state later) are not a tail: their
    /// messages are on their way to the ingest.
    fn new_session_state(&self, session_id: &str) -> SessionUploadState {
        let marker_path = marker_path_for(&self.inner.recordings_dir, session_id);
        let acked = read_marker(&marker_path).unwrap_or(0);
        let spool_last = self
            .with_session_spool(session_id, |spool, _| spool.last_seq_at_open())
            .flatten()
            .filter(|last| *last > acked);
        if let Some(last) = spool_last {
            info!(
                session_id,
                acknowledged_seq = acked,
                spooled_through = last,
                "uploader: the spool holds frames the hub has not acknowledged; sending them"
            );
        }
        SessionUploadState {
            pending: VecDeque::new(),
            spilled_from: spool_last.map(|_| acked + 1),
            observed_through: spool_last.unwrap_or(acked).max(acked),
            dropped: upload_dropped(&self.inner.recordings_dir, session_id).unwrap_or_default(),
            drop_run: None,
            in_flight: (0, 0),
            acknowledged_seq: acked,
            backoff_step: 0,
            aborted: false,
            refusal: RefusalStreak::default(),
            resumed: false,
            upload_task: None,
            wake: Arc::new(tokio::sync::Notify::new()),
            marker_path,
        }
    }

    /// Whether the session's queue is at its memory bound.
    fn at_bound(&self, entry: &SessionUploadState) -> bool {
        let (max_frames, max_bytes) = self.inner.queue_bound;
        entry.pending.len() + entry.in_flight.0 >= max_frames
            || frames_bytes(&entry.pending) + entry.in_flight.1 >= max_bytes
    }

    /// Read spilled frames back from the spool into the queue, up to the
    /// bound, once the queue has drained below half of it.
    fn refill(&self, session_id: &str, entry: &mut SessionUploadState) {
        let Some(from) = entry.spilled_from else {
            return;
        };
        let (bound_frames, bound_bytes) = self.inner.queue_bound;
        let frames = entry.pending.len() + entry.in_flight.0;
        let bytes = frames_bytes(&entry.pending) + entry.in_flight.1;
        if frames * 2 > bound_frames || bytes * 2 > bound_bytes {
            return;
        }
        let (max_frames, max_bytes) = (
            bound_frames.saturating_sub(frames),
            bound_bytes.saturating_sub(bytes),
        );
        let read = self.with_session_spool(session_id, |spool, _| {
            spool.read_from(from, max_frames, max_bytes)
        });
        match read {
            Some(Ok((frames, reached_end))) => {
                let mut next = from;
                for frame in frames {
                    next = frame.seq + 1;
                    entry.observed_through = entry.observed_through.max(frame.seq);
                    if frame.seq > entry.acknowledged_seq {
                        entry.pending.push_back(frame);
                    }
                }
                entry.spilled_from = (!reached_end).then_some(next);
            }
            Some(Err(err)) => {
                warn!(
                    session_id,
                    error = %err,
                    "uploader: the session's upload spool cannot be read; trying again"
                );
            }
            None => {
                // The spool went away (sessions are no longer spooled): what
                // it held cannot be read back.
                tracing::error!(
                    session_id,
                    spilled_from = from,
                    "uploader: the session's spooled frames cannot be read back"
                );
                entry.spilled_from = None;
            }
        }
    }

    /// Delete the spool segments the hub has acknowledged in full.
    fn acknowledge_spool(&self, session_id: &str, acked: u64) {
        if let Some(Err(err)) =
            self.with_session_spool(session_id, |spool, _| spool.acknowledge(acked))
        {
            warn!(session_id, error = %err, "uploader: cannot delete acknowledged spool segments");
        }
    }

    /// Drop `seq`, the newest frame, which neither the spool nor the queue
    /// can take (see the module documentation).
    fn drop_frame(&self, session_id: &str, entry: &mut SessionUploadState, seq: u64) {
        entry.dropped.add(seq);
        let run = entry.drop_run.get_or_insert((seq, seq, 0));
        run.1 = seq;
        run.2 += 1;
        if run.2 == 1 {
            warn!(
                session_id,
                first_dropped_seq = seq,
                "uploader: the spool is full and the upload queue at its bound; dropping the newest frames until the queue drains"
            );
        }
        // The marker is kept current without a write per frame.
        if run.2 == 1 || run.2.is_multiple_of(256) {
            self.write_dropped(session_id, &entry.dropped);
        }
    }

    /// A frame was queued again: end the current run of drops, if one is
    /// running, with its error log and the marker brought up to date.
    fn end_drop_run(&self, session_id: &str, entry: &mut SessionUploadState) {
        let Some((first, last, count)) = entry.drop_run.take() else {
            return;
        };
        tracing::error!(
            session_id,
            dropped_frames = count,
            first_dropped_seq = first,
            last_dropped_seq = last,
            dropped_in_all = entry.dropped.dropped_frames,
            "uploader: frames were dropped: the spool was full and the upload queue at its bound; the hub never receives them"
        );
        self.write_dropped(session_id, &entry.dropped);
    }

    fn write_dropped(&self, session_id: &str, dropped: &UploadDropped) {
        let path = dropped_path_for(&self.inner.recordings_dir, session_id);
        if let Err(err) = crate::upload_refusal::write_json_atomic(&path, dropped) {
            warn!(session_id, error = %err, "uploader: cannot write the .upload-dropped marker");
        }
    }

    /// Load every session whose spool holds frames the hub has not
    /// acknowledged, and start sending them: a daemon's start, so a session
    /// that ended while the hub was away is sent although its recorder never
    /// reconnects. Returns how many sessions it found.
    pub async fn resume_spooled_sessions(&self) -> usize {
        if self.inner.spool.is_none() {
            return 0;
        }
        let dir = self.inner.recordings_dir.clone();
        let sessions = tokio::task::spawn_blocking(move || -> Vec<String> {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Vec::new();
            };
            entries
                .filter_map(Result::ok)
                .filter(|entry| UploadSpool::exists_in(&entry.path()))
                .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                .filter(|name| ah_rest_server::ahr_events::is_safe_session_id_component(name))
                .collect()
        })
        .await
        .unwrap_or_default();
        let mut resumed = 0;
        for session_id in sessions {
            if self.load_and_drive(&session_id).await {
                resumed += 1;
            }
        }
        if resumed > 0 {
            info!(
                sessions = resumed,
                "uploader: sending the spooled tails of sessions an earlier daemon left"
            );
        }
        resumed
    }

    /// Load `session_id`'s state if it is not loaded, and start its driver
    /// when it has frames to send. True when it has.
    async fn load_and_drive(&self, session_id: &str) -> bool {
        let mut guard = self.inner.state.lock().await;
        let entry = guard
            .entry(session_id.to_string())
            .or_insert_with(|| self.new_session_state(session_id));
        let owes = !entry.aborted && (entry.spilled_from.is_some() || !entry.pending.is_empty());
        if owes {
            if entry.upload_task.is_none() {
                let driver = self.spawn_driver(session_id.to_string(), Arc::clone(&entry.wake));
                entry.upload_task = Some(driver);
            }
            entry.wake.notify_one();
        }
        owes
    }

    /// Stop every session's driver and ingest, as a daemon that exits does:
    /// what is not acknowledged stays in the spool for the next daemon.
    pub async fn stop(&self) {
        self.inner.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.inner.senders.lock() {
            Ok(mut senders) => senders.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
        let mut guard = self.inner.state.lock().await;
        for entry in guard.values_mut() {
            if let Some(task) = entry.upload_task.take() {
                task.abort();
            }
        }
        guard.clear();
        drop(guard);
        match self.inner.spools.lock() {
            Ok(mut spools) => spools.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }

    /// Spawn the per-session driver task. Each iteration waits for frames
    /// (`wake`, with no polling while the session is idle), lingers
    /// `batch_interval` if one is set, and flushes up to `batch_size` of them.
    /// Frames queued while that append is in flight wait for it and go in the
    /// next one, so batches form only under load. A failed append's backoff
    /// is waited out in [`Self::flush_session_once`].
    fn spawn_driver(&self, session_id: String, wake: Arc<tokio::sync::Notify>) -> JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if this.inner.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                if !this.has_pending(&session_id).await {
                    wake.notified().await;
                    continue;
                }
                if !this.inner.batch_interval.is_zero() {
                    tokio::time::sleep(this.inner.batch_interval).await;
                }
                let cont = this.flush_session_once(&session_id).await;
                if !cont {
                    break;
                }
            }
        })
    }

    /// Whether `session_id` has frames waiting to be sent.
    async fn has_pending(&self, session_id: &str) -> bool {
        let guard = self.inner.state.lock().await;
        guard
            .get(session_id)
            .is_some_and(|entry| !entry.pending.is_empty() || entry.spilled_from.is_some())
    }

    /// Spawn the per-session ingest task that drains the producer
    /// channel into `state[session].pending`. Lazily initializes the
    /// state row on the first received frame and spawns the upload
    /// driver. Exits when the channel closes.
    fn spawn_ingest(
        &self,
        session_id: String,
        mut rx: mpsc::UnboundedReceiver<(EncodedFrame, bool)>,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            while let Some(first) = rx.recv().await {
                let mut batch = Vec::with_capacity(8);
                batch.push(first);
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this.inner.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let mut guard = this.inner.state.lock().await;
                let entry = guard
                    .entry(session_id.clone())
                    .or_insert_with(|| this.new_session_state(&session_id));
                if entry.aborted {
                    continue;
                }
                for (frame, spooled) in batch {
                    // Already queued (a refill read it from the spool before
                    // its message arrived), spilled, or acknowledged.
                    if frame.seq <= entry.observed_through.max(entry.acknowledged_seq) {
                        continue;
                    }
                    entry.observed_through = frame.seq;
                    let full = entry.spilled_from.is_some() || this.at_bound(entry);
                    if !spooled && full {
                        // Neither the spool (full, or none: a third-party
                        // session) nor the queue can take it, and it may not
                        // go ahead of the frames waiting in the spool: the
                        // newest frame is dropped, visibly.
                        this.drop_frame(&session_id, entry, frame.seq);
                    } else if spooled && full {
                        // Past the bound: it waits in the spool, behind the
                        // frames already waiting there.
                        entry.spilled_from.get_or_insert(frame.seq);
                        this.end_drop_run(&session_id, entry);
                    } else {
                        this.end_drop_run(&session_id, entry);
                        entry.pending.push_back(frame);
                    }
                }
                if entry.upload_task.is_none() {
                    let driver = this.spawn_driver(session_id.clone(), Arc::clone(&entry.wake));
                    entry.upload_task = Some(driver);
                }
                entry.wake.notify_one();
            }
        });
    }

    /// One flush iteration. Returns false if the driver should exit
    /// (session aborted or no work to do for many ticks). The current
    /// implementation always returns true for simplicity — the daemon's
    /// shutdown path aborts the JoinHandle.
    async fn flush_session_once(&self, session_id: &str) -> bool {
        let (drain, sleep_ms): (Option<Vec<EncodedFrame>>, Option<u64>) = {
            let mut guard = self.inner.state.lock().await;
            let Some(entry) = guard.get_mut(session_id) else {
                return false;
            };
            if entry.aborted {
                return false;
            }
            self.refill(session_id, entry);
            if entry.pending.is_empty() {
                // Frames wait in a spool that could not be read just now: try
                // again in a while rather than at once.
                let unreadable = entry.spilled_from.is_some();
                drop(guard);
                if unreadable {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                return true;
            }
            // Apply backoff if previous attempt failed.
            let sleep_ms = backoff_ms(entry.backoff_step);
            let mut take_n = self.inner.batch_size.min(entry.pending.len());
            // Always honor configured batch_size as upper bound.
            if take_n == 0 {
                take_n = entry.pending.len();
            }
            let batch = take_batch(&mut entry.pending, take_n);
            entry.in_flight = (
                batch.len(),
                batch.iter().map(|frame| frame.record_bytes.len()).sum(),
            );
            (Some(batch), Some(sleep_ms))
        };

        if let Some(ms) = sleep_ms {
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }

        let Some(batch) = drain else {
            return true;
        };
        if batch.is_empty() {
            return true;
        }

        let last_seq = batch.last().map(|f| f.seq).unwrap_or(0);
        let body = encode_append_body(&batch, last_seq);
        let result = self.inner.client.recording_append(session_id, &body).await;

        match result {
            Ok(RecordingAppendResponse { acknowledged_seq }) => {
                let mut guard = self.inner.state.lock().await;
                if let Some(entry) = guard.get_mut(session_id) {
                    entry.in_flight = (0, 0);
                    entry.acknowledged_seq = entry.acknowledged_seq.max(acknowledged_seq);
                    entry.backoff_step = 0;
                    if entry.refusal.accepted() {
                        info!(
                            session_id,
                            "uploader: the hub accepts the session's upload again"
                        );
                    }
                    // Re-queue any frame the server did not acknowledge (a
                    // server may ack less than it was sent), preserving order,
                    // so the tail is retried rather than dropped. With a server
                    // that acks everything it persists this is a no-op.
                    let acked = entry.acknowledged_seq;
                    for frame in batch.into_iter().rev() {
                        if frame.seq > acked {
                            entry.pending.push_front(frame);
                        }
                    }
                    let marker = entry.marker_path.clone();
                    let resumed = !std::mem::replace(&mut entry.resumed, true);
                    drop(guard);
                    if let Err(e) = write_marker_atomic(&marker, acked) {
                        warn!(session_id, error = %e, "uploader: failed to write .uploaded marker");
                    }
                    // A stop an earlier daemon recorded is over once the hub
                    // accepts this one's upload of the session.
                    if resumed {
                        if let Err(e) = crate::upload_refusal::remove_upload_stopped(
                            &self.inner.recordings_dir,
                            session_id,
                        ) {
                            warn!(session_id, error = %e, "uploader: failed to remove the .upload-stopped marker");
                        }
                    }
                    self.acknowledge_spool(session_id, acked);
                }
                true
            }
            Err(err) => {
                let failure = classify_failure(&err);
                let mut guard = self.inner.state.lock().await;
                if let Some(entry) = guard.get_mut(session_id) {
                    entry.in_flight = (0, 0);
                    // Push the batch back to the front in original order.
                    for frame in batch.into_iter().rev() {
                        entry.pending.push_front(frame);
                    }
                    let window = self.inner.cutover_buffer;
                    let stop = match failure {
                        Failure::Transient => None,
                        Failure::Final(status) => {
                            Some((Some(status), format!("the hub refused the upload: {err}")))
                        }
                        Failure::NoCredential => {
                            Some((None, format!("no credential for the upload: {err}")))
                        }
                        Failure::RefusedForNow(status)
                            if self
                                .inner
                                .shutting_down
                                .load(std::sync::atomic::Ordering::SeqCst) =>
                        {
                            Some((
                                Some(status),
                                format!(
                                    "the hub answered {status} while the daemon was shutting down: {err}"
                                ),
                            ))
                        }
                        Failure::RefusedForNow(status) => match entry.refusal.refused(window) {
                            Refused::Stop { for_how_long } => Some((
                                Some(status),
                                format!(
                                    "{}: {err}",
                                    crate::upload_refusal::window_exceeded_reason(
                                        status,
                                        for_how_long,
                                        window
                                    )
                                ),
                            )),
                            Refused::Retry { for_how_long } => {
                                warn!(
                                    session_id,
                                    status,
                                    refused_for_secs = for_how_long.as_secs(),
                                    window_secs = window.as_secs(),
                                    "uploader: the hub refuses the session's upload; retrying for the cutover window"
                                );
                                None
                            }
                        },
                    };
                    if let Some((status, reason)) = stop {
                        tracing::error!(
                            session_id,
                            status,
                            reason = %reason,
                            "uploader: the session's upload has stopped; its frames stay in events.ahr and its upload spool"
                        );
                        let mut marker = UploadStopped::now(status, reason, entry.acknowledged_seq);
                        let session_dir = self.inner.recordings_dir.join(session_id);
                        if UploadSpool::exists_in(&session_dir) {
                            marker.spool = Some(UploadSpool::location(&session_dir));
                        }
                        if let Err(e) = crate::upload_refusal::write_upload_stopped(
                            &self.inner.recordings_dir,
                            session_id,
                            &marker,
                        ) {
                            warn!(session_id, error = %e, "uploader: failed to write the .upload-stopped marker");
                        }
                        entry.aborted = true;
                        entry.pending.clear();
                        // The spool keeps them, for the next daemon.
                        entry.spilled_from = None;
                        return false;
                    }
                    entry.backoff_step = (entry.backoff_step + 1).min(BACKOFF_LADDER.len() - 1);
                    debug!(
                        session_id,
                        next_backoff_ms = backoff_ms(entry.backoff_step),
                        error = %err,
                        "uploader: transient failure, will retry"
                    );
                }
                true
            }
        }
    }

    /// Best-effort flush all pending frames within `deadline`. Used on
    /// graceful shutdown.
    pub async fn flush_all_for_shutdown(&self, deadline: Duration) {
        self.inner.shutting_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let start = std::time::Instant::now();
        loop {
            let session_ids: Vec<String> = {
                let guard = self.inner.state.lock().await;
                guard
                    .iter()
                    .filter(|(_, s)| {
                        !s.aborted && (!s.pending.is_empty() || s.spilled_from.is_some())
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            if session_ids.is_empty() {
                return;
            }
            for sid in session_ids {
                let _ = self.flush_session_once(&sid).await;
            }
            if start.elapsed() >= deadline {
                return;
            }
        }
    }

    /// Synchronously force-drain the session's event spool to the upstream
    /// server and block until the server's `acknowledged_seq` covers every
    /// frame that has been observed for the session.
    ///
    /// This is the synchronous flush trigger used by
    /// `ah agent command switch-os` (Session-Leadership-Migration M0). Unlike
    /// the background driver — which sends whenever frames are queued and tolerates
    /// transient failures indefinitely — this call:
    ///
    /// 1. Waits (up to `deadline`) for all frames already handed to
    ///    [`Self::enqueue`] to be drained into the pending queue, so a caller
    ///    that enqueues-then-flushes never races the ingest task, and pins the
    ///    high-water-mark that "the full recorded history" means.
    /// 2. Repeatedly pushes the pending queue to the server, **re-queuing any
    ///    frame the server has not yet acknowledged**, until
    ///    `acknowledged_seq >= high_water_mark`. (The background driver drops
    ///    frames once popped; a synchronous handoff cannot, or it would proceed
    ///    on a partial flush when a server acks less than it was sent.)
    /// 3. Returns the acknowledged high-water-mark once the full recorded
    ///    history is durable on the server.
    ///
    /// Returns an error if the session upload was aborted (terminal server
    /// error) or if `deadline` elapses before the server acknowledges all
    /// frames — the migration must NOT proceed on a partial flush.
    ///
    /// `target_seq` is the highest producer sequence the caller expects to be
    /// durable (e.g. the recorder's current high-water-mark). Pass `None` to
    /// flush whatever the uploader has already observed.
    pub async fn flush_and_block_until_acked(
        &self,
        session_id: &str,
        target_seq: Option<u64>,
        deadline: Duration,
    ) -> Result<u64> {
        let start = std::time::Instant::now();

        // Phase 1: make sure the frames the caller enqueued have actually
        // landed in the pending queue before we decide what "all frames"
        // means. Without this a fast enqueue→flush caller could observe an
        // empty queue and return prematurely.
        if let Some(target) = target_seq {
            if !self.wait_until_observed_seq(session_id, target, deadline).await {
                anyhow::bail!(
                    "switch-os flush timed out waiting for session {session_id} to observe seq {target} \
                     (observed {}); refusing to proceed on a partial flush",
                    self.observed_seq(session_id).await
                );
            }
        }

        // Pin the high-water-mark that must be acknowledged: the caller's
        // target (if any) OR the highest seq already observed for the session.
        let high_water_mark = {
            let guard = self.inner.state.lock().await;
            let Some(entry) = guard.get(session_id) else {
                // No frames were ever enqueued for this session: the recorded
                // history is trivially fully acked.
                return Ok(0);
            };
            let observed = entry
                .pending
                .back()
                .map(|f| f.seq)
                .unwrap_or(entry.acknowledged_seq)
                .max(entry.acknowledged_seq)
                .max(entry.observed_through);
            target_seq.unwrap_or(0).max(observed)
        };

        // Phase 2: drive synchronous flushes until the server has acknowledged
        // the pinned high-water-mark.
        loop {
            // Fast exit when the server is already caught up.
            {
                let guard = self.inner.state.lock().await;
                match guard.get(session_id) {
                    None => return Ok(0),
                    Some(entry) => {
                        if entry.aborted {
                            anyhow::bail!(
                                "switch-os flush cannot complete: upstream upload for session \
                                 {session_id} was aborted by a terminal server error"
                            );
                        }
                        if entry.acknowledged_seq >= high_water_mark {
                            return Ok(entry.acknowledged_seq);
                        }
                    }
                }
            }

            if start.elapsed() >= deadline {
                let acked = self.acknowledged_seq(session_id).await;
                anyhow::bail!(
                    "switch-os flush timed out for session {session_id}: acknowledged_seq {acked} \
                     does not yet cover the recorded high-water-mark {high_water_mark}; \
                     refusing to proceed on a partial flush"
                );
            }

            let made_progress = self.flush_once_requeue_unacked(session_id).await?;
            if !made_progress {
                // No frames were pushed this round (e.g. transient failure that
                // re-queued everything); yield briefly so we don't spin, then
                // let the deadline check above bound the wait.
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// One synchronous flush attempt that, unlike the background driver, pushes
    /// unacknowledged frames back to the front of the queue so nothing is lost
    /// when the server acknowledges less than it was sent. Returns `true` if a
    /// batch was sent (regardless of how much was acked), `false` if there was
    /// nothing pending to send.
    async fn flush_once_requeue_unacked(&self, session_id: &str) -> Result<bool> {
        // Drain a batch under the lock.
        let batch = {
            let mut guard = self.inner.state.lock().await;
            let Some(entry) = guard.get_mut(session_id) else {
                return Ok(false);
            };
            if entry.aborted {
                anyhow::bail!(
                    "switch-os flush cannot complete: upstream upload for session {session_id} \
                     was aborted by a terminal server error"
                );
            }
            self.refill(session_id, entry);
            if entry.pending.is_empty() {
                return Ok(false);
            }
            let take_n = if self.inner.batch_size == 0 {
                entry.pending.len()
            } else {
                self.inner.batch_size.min(entry.pending.len())
            };
            let batch = take_batch(&mut entry.pending, take_n);
            entry.in_flight = (
                batch.len(),
                batch.iter().map(|frame| frame.record_bytes.len()).sum(),
            );
            batch
        };

        let last_seq = batch.last().map(|f| f.seq).unwrap_or(0);
        let body = encode_append_body(&batch, last_seq);
        let result = self.inner.client.recording_append(session_id, &body).await;

        let mut guard = self.inner.state.lock().await;
        let Some(entry) = guard.get_mut(session_id) else {
            return Ok(true);
        };
        entry.in_flight = (0, 0);
        match result {
            Ok(RecordingAppendResponse { acknowledged_seq }) => {
                entry.acknowledged_seq = entry.acknowledged_seq.max(acknowledged_seq);
                entry.backoff_step = 0;
                // Re-queue any frame the server did not acknowledge, preserving
                // order, so a partial ack is retried rather than dropped.
                let acked = entry.acknowledged_seq;
                for frame in batch.into_iter().rev() {
                    if frame.seq > acked {
                        entry.pending.push_front(frame);
                    }
                }
                let marker = entry.marker_path.clone();
                drop(guard);
                if let Err(e) = write_marker_atomic(&marker, acked) {
                    warn!(session_id, error = %e, "uploader: failed to write .uploaded marker");
                }
                self.acknowledge_spool(session_id, acked);
                Ok(true)
            }
            Err(err) => {
                // Push the whole batch back in original order to retry.
                for frame in batch.into_iter().rev() {
                    entry.pending.push_front(frame);
                }
                // A cutover's refusal is retried until the caller's own
                // deadline; only a final one ends the flush at once.
                if matches!(
                    classify_failure(&err),
                    Failure::Final(_) | Failure::NoCredential
                ) {
                    entry.aborted = true;
                    entry.pending.clear();
                    entry.spilled_from = None;
                    anyhow::bail!(
                        "switch-os flush cannot complete: upstream upload for session {session_id} \
                         hit a terminal server error: {err}"
                    );
                }
                entry.backoff_step = (entry.backoff_step + 1).min(BACKOFF_LADDER.len() - 1);
                debug!(
                    session_id,
                    error = %err,
                    "switch-os flush: transient failure, will retry"
                );
                Ok(true)
            }
        }
    }

    /// Issue a `finalize` POST upstream for the given session.
    pub async fn finalize(&self, session_id: &str, final_event_seq: u64) -> Result<()> {
        let body = RecordingFinalizeRequest { final_event_seq };
        self.inner
            .client
            .recording_finalize(session_id, &body)
            .await
            .map_err(|e| anyhow::anyhow!("recording_finalize failed: {e}"))?;
        Ok(())
    }

    /// Test helper: number of pending frames for a session.
    #[doc(hidden)]
    pub async fn pending_len_for_tests(&self, session_id: &str) -> usize {
        let guard = self.inner.state.lock().await;
        guard.get(session_id).map(|s| s.pending.len()).unwrap_or(0)
    }

    /// Highest sequence number the upstream server has acknowledged for a session.
    pub async fn acknowledged_seq(&self, session_id: &str) -> u64 {
        let guard = self.inner.state.lock().await;
        guard.get(session_id).map(|s| s.acknowledged_seq).unwrap_or(0)
    }

    /// Highest sequence number that has either reached the pending queue or
    /// already been acknowledged by the upstream server.
    pub async fn observed_seq(&self, session_id: &str) -> u64 {
        let guard = self.inner.state.lock().await;
        guard
            .get(session_id)
            .map(|s| {
                s.pending
                    .back()
                    .map(|frame| frame.seq)
                    .unwrap_or(s.acknowledged_seq)
                    .max(s.acknowledged_seq)
                    .max(s.observed_through)
            })
            .unwrap_or(0)
    }

    /// Wait briefly for the per-session ingest task to observe frames
    /// submitted through [`Self::enqueue`]. This closes the shutdown race
    /// where a producer enqueues frames and immediately calls
    /// [`Self::flush_all_for_shutdown`] before the mpsc receiver has moved
    /// them into the pending queue.
    pub async fn wait_until_observed_seq(
        &self,
        session_id: &str,
        target_seq: u64,
        deadline: Duration,
    ) -> bool {
        let start = std::time::Instant::now();
        loop {
            if self.observed_seq(session_id).await >= target_seq {
                return true;
            }
            if start.elapsed() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Test helper: acknowledged_seq for a session (in-memory).
    #[doc(hidden)]
    pub async fn acknowledged_seq_for_tests(&self, session_id: &str) -> u64 {
        self.acknowledged_seq(session_id).await
    }
}

fn encode_append_body(batch: &[EncodedFrame], last_event_seq: u64) -> RecordingAppendRequest {
    let mut frames = Vec::with_capacity(batch.iter().map(|f| 4 + f.record_bytes.len()).sum());
    for f in batch {
        let len = f.record_bytes.len() as u32;
        frames.extend_from_slice(&len.to_le_bytes());
        frames.extend_from_slice(&f.record_bytes);
    }
    RecordingAppendRequest {
        frames,
        last_event_seq,
    }
}

const BACKOFF_LADDER: [u64; 6] = [1_000, 2_000, 5_000, 10_000, 30_000, 60_000];

fn backoff_ms(step: usize) -> u64 {
    if step == 0 {
        0
    } else {
        BACKOFF_LADDER[(step - 1).min(BACKOFF_LADDER.len() - 1)]
    }
}

fn marker_path_for(recordings_dir: &std::path::Path, session_id: &str) -> PathBuf {
    let events = recordings_dir.join(session_id).join("events.ahr");
    let mut s = events.into_os_string();
    s.push(".uploaded");
    PathBuf::from(s)
}

fn read_marker(path: &std::path::Path) -> Option<u64> {
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: UploadedMarker = serde_json::from_str(&raw).ok()?;
    Some(parsed.acknowledged_seq)
}

fn write_marker_atomic(path: &std::path::Path, acknowledged_seq: u64) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let body = serde_json::to_string(&UploadedMarker { acknowledged_seq })
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Resume helper: read the marker file for the given session if it
/// exists. Public so the daemon's startup wiring can pre-load
/// acknowledged offsets if needed.
pub fn read_acknowledged_offset(recordings_dir: &std::path::Path, session_id: &str) -> u64 {
    let path = marker_path_for(recordings_dir, session_id);
    read_marker(&path).unwrap_or(0)
}

/// Whether the M10 upload server holds `session_id`: its upload marker
/// exists, which the uploader writes when the server first acknowledges a
/// batch of the session's records. The periodic badge detector delivers a
/// request's merge observation to the `--remote-server` only when it holds
/// one of the request's sessions (`specs/Public-Telemetry-Badges.md` §2
/// item 2, D6).
pub fn server_holds_session(recordings_dir: &std::path::Path, session_id: &str) -> bool {
    ah_rest_server::ahr_events::is_safe_session_id_component(session_id)
        && read_marker(&marker_path_for(recordings_dir, session_id)).is_some()
}

/// Initialize the uploader's per-session in-memory state from the
/// on-disk `.uploaded` marker. The producer side calls this when
/// adopting a partially-uploaded session after daemon restart.
pub async fn ensure_session_loaded(uploader: &AhrUploader, session_id: &str) {
    {
        let guard = uploader.inner.state.lock().await;
        if guard.contains_key(session_id) {
            return;
        }
    }
    // Loads the acknowledged boundary, and starts sending what the spool
    // holds past it.
    uploader.load_and_drive(session_id).await;
    let acked = uploader.acknowledged_seq(session_id).await;
    if acked > 0 {
        info!(
            session_id,
            acknowledged_seq = acked,
            "uploader: resumed from marker"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};

    #[test]
    fn marker_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-x";
        std::fs::create_dir_all(tmp.path().join(session_id)).unwrap();
        let path = marker_path_for(tmp.path(), session_id);
        write_marker_atomic(&path, 42).unwrap();
        assert_eq!(read_marker(&path), Some(42));
        assert_eq!(read_acknowledged_offset(tmp.path(), session_id), 42);
    }

    #[test]
    fn encode_append_body_format() {
        let r1 = Record::AgentEvent(RecAgentEvent::new(
            1,
            0,
            EVENT_TAG_AGENT_MESSAGE,
            b"a".to_vec(),
        ));
        let r2 = Record::AgentEvent(RecAgentEvent::new(
            2,
            1,
            EVENT_TAG_AGENT_MESSAGE,
            b"bb".to_vec(),
        ));
        let f1 = EncodedFrame::from_record(1, &r1).unwrap();
        let f2 = EncodedFrame::from_record(2, &r2).unwrap();
        let body = encode_append_body(&[f1.clone(), f2.clone()], 2);
        assert_eq!(body.last_event_seq, 2);
        // Verify there are two length-prefixed records back-to-back.
        let len1 = u32::from_le_bytes(body.frames[..4].try_into().unwrap()) as usize;
        assert_eq!(len1, f1.record_bytes.len());
        let after_first = 4 + len1;
        let len2 = u32::from_le_bytes(body.frames[after_first..after_first + 4].try_into().unwrap())
            as usize;
        assert_eq!(len2, f2.record_bytes.len());
    }

    /// hub-ha's review of 46d17d8bb207: a setting given once the uploader is
    /// shared (here, cloned) is not silently ignored.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "AhrUploader::with_queue_bound given after the uploader was shared")]
    fn a_setting_given_after_the_uploader_is_shared_is_not_silently_ignored() {
        let client = RestClient::from_url("http://127.0.0.1:9", AuthConfig::default())
            .expect("a REST client");
        let tmp = tempfile::tempdir().unwrap();
        let uploader = AhrUploader::with_client(client, tmp.path().to_path_buf());
        let _shared = uploader.clone();
        let _ = uploader.with_queue_bound(8, usize::MAX);
    }

    #[test]
    fn a_setting_given_before_the_uploader_is_shared_applies() {
        let client = RestClient::from_url("http://127.0.0.1:9", AuthConfig::default())
            .expect("a REST client");
        let tmp = tempfile::tempdir().unwrap();
        let uploader =
            AhrUploader::with_client(client, tmp.path().to_path_buf()).with_queue_bound(8, 1024);
        assert_eq!(uploader.inner.queue_bound, (8, 1024));
    }

    #[test]
    fn a_batch_never_spans_a_gap_in_the_sequence_numbers() {
        let frame = |seq: u64| EncodedFrame {
            seq,
            record_bytes: Vec::new(),
        };
        let mut pending: VecDeque<EncodedFrame> = [5, 6, 7, 10, 11, 13].map(frame).into();
        let seqs = |batch: Vec<EncodedFrame>| batch.iter().map(|f| f.seq).collect::<Vec<_>>();
        assert_eq!(seqs(take_batch(&mut pending, 32)), vec![5, 6, 7]);
        assert_eq!(seqs(take_batch(&mut pending, 1)), vec![10]);
        assert_eq!(seqs(take_batch(&mut pending, 32)), vec![11]);
        assert_eq!(seqs(take_batch(&mut pending, 32)), vec![13]);
        assert!(take_batch(&mut pending, 32).is_empty());
    }

    #[test]
    fn the_dropped_marker_merges_consecutive_numbers_and_caps_its_ranges() {
        let mut dropped = UploadDropped::default();
        for seq in [3, 4, 5, 9, 10] {
            dropped.add(seq);
        }
        assert_eq!(dropped.dropped_frames, 5);
        assert_eq!(dropped.ranges, vec![[3, 5], [9, 10]]);
        for seq in (100..).step_by(2).take(MAX_DROPPED_RANGES) {
            dropped.add(seq);
        }
        assert_eq!(dropped.ranges.len(), MAX_DROPPED_RANGES);
        assert!(dropped.ranges_truncated);
    }

    #[test]
    fn backoff_ladder_progression() {
        assert_eq!(backoff_ms(0), 0);
        assert_eq!(backoff_ms(1), 1000);
        assert_eq!(backoff_ms(2), 2000);
        assert_eq!(backoff_ms(6), 60_000);
        assert_eq!(backoff_ms(99), 60_000);
    }
}
