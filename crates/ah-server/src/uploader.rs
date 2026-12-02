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
//! for good, visibly: an error log, and an [`UploadStopped`] marker beside the
//! session's recording (`<events.ahr>.upload-stopped`, [`upload_stopped`]) for
//! whatever shows the session's state. The frames stay in `events.ahr`.
//! During the shutdown flush ([`AhrUploader::flush_all_for_shutdown`]) a
//! refusal ends the upload at once, the same visible way: that flush has a
//! short deadline of its own, and retrying would hold a finished session's
//! result past it (Self-Hosted-Fleet M4).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest,
};
use ah_rest_client::{RestClient, RestClientError, auth::AuthConfig};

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

/// How long `401`, `403` and `404` are retried before a session's upload
/// stops: the default of `[hub] cutover-buffer`, the longest hub stop a
/// deployment's cutover may take (FHA-AREQ5).
pub const DEFAULT_CUTOVER_BUFFER: Duration = Duration::from_secs(30 * 60);

/// Why and when a session's upload stopped for good: written beside the
/// session's recording as `<events.ahr>.upload-stopped`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UploadStopped {
    /// The HTTP status of the last refusal, when the hub answered one.
    pub status: Option<u16>,
    /// What stopped it, in words.
    pub reason: String,
    /// When it stopped (RFC 3339).
    pub stopped_at: String,
    /// The last sequence number the hub acknowledged.
    pub acknowledged_seq: u64,
}

/// What a failed append means for the session's upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// Retry with backoff, without a limit (network, `5xx`).
    Transient,
    /// Retry with backoff for the cutover window (`401`, `403`, `404`).
    RefusedForNow(u16),
    /// Stop at once (any other `4xx`, or no credential can be had).
    Final(Option<u16>),
}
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
    acknowledged_seq: u64,
    backoff_step: usize,
    aborted: bool,
    /// When the current run of `401`/`403`/`404` answers began; cleared by
    /// any accepted append.
    refused_since: Option<std::time::Instant>,
    upload_task: Option<JoinHandle<()>>,
    /// Wakes the session's driver when frames are queued: one driver per
    /// session, so `notify_one` keeps the wake for a driver that is not
    /// waiting yet.
    wake: Arc<tokio::sync::Notify>,
    /// Path to the sidecar `<events.ahr>.uploaded` file for this session.
    marker_path: PathBuf,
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
    senders: std::sync::Mutex<HashMap<String, mpsc::UnboundedSender<EncodedFrame>>>,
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
                batch_size: DEFAULT_BATCH_SIZE,
                batch_interval: DEFAULT_BATCH_INTERVAL,
                cutover_buffer: DEFAULT_CUTOVER_BUFFER,
                shutting_down: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// How long `401`, `403` and `404` answers are retried before a session's
    /// upload stops (`[hub] cutover-buffer`; [`DEFAULT_CUTOVER_BUFFER`]).
    pub fn with_cutover_buffer(mut self, window: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.cutover_buffer = window;
        }
        self
    }

    /// Test/dev helper: override the batch knobs: at most `size` frames per
    /// append, and `interval` of linger before each flush (none by default).
    pub fn with_batch_params(mut self, size: usize, interval: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.batch_size = size;
            inner.batch_interval = interval;
        }
        self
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
        let mut senders = match self.inner.senders.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let tx = senders.entry(session_id.to_string()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel::<EncodedFrame>();
            self.spawn_ingest(session_id.to_string(), rx);
            tx
        });
        // Unbounded channel: send is non-blocking; only fails if the
        // ingest task has dropped its receiver, which we treat as
        // "session aborted" — silently drop.
        let _ = tx.send(frame);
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
        guard.get(session_id).is_some_and(|entry| !entry.pending.is_empty())
    }

    /// Spawn the per-session ingest task that drains the producer
    /// channel into `state[session].pending`. Lazily initializes the
    /// state row on the first received frame and spawns the upload
    /// driver. Exits when the channel closes.
    fn spawn_ingest(&self, session_id: String, mut rx: mpsc::UnboundedReceiver<EncodedFrame>) {
        let this = self.clone();
        tokio::spawn(async move {
            while let Some(first) = rx.recv().await {
                let mut batch = Vec::with_capacity(8);
                batch.push(first);
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let mut guard = this.inner.state.lock().await;
                let entry = guard.entry(session_id.clone()).or_insert_with(|| {
                    let marker_path = marker_path_for(&this.inner.recordings_dir, &session_id);
                    let acked = read_marker(&marker_path).unwrap_or(0);
                    SessionUploadState {
                        pending: VecDeque::new(),
                        acknowledged_seq: acked,
                        backoff_step: 0,
                        aborted: false,
                        refused_since: None,
                        upload_task: None,
                        wake: Arc::new(tokio::sync::Notify::new()),
                        marker_path,
                    }
                });
                if entry.aborted {
                    continue;
                }
                for frame in batch {
                    if frame.seq <= entry.acknowledged_seq {
                        continue;
                    }
                    entry.pending.push_back(frame);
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
            if entry.pending.is_empty() {
                return true;
            }
            // Apply backoff if previous attempt failed.
            let sleep_ms = backoff_ms(entry.backoff_step);
            let mut take_n = self.inner.batch_size.min(entry.pending.len());
            // Always honor configured batch_size as upper bound.
            if take_n == 0 {
                take_n = entry.pending.len();
            }
            let mut batch = Vec::with_capacity(take_n);
            for _ in 0..take_n {
                if let Some(f) = entry.pending.pop_front() {
                    batch.push(f);
                }
            }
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
                    entry.acknowledged_seq = entry.acknowledged_seq.max(acknowledged_seq);
                    entry.backoff_step = 0;
                    if entry.refused_since.take().is_some() {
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
                    drop(guard);
                    if let Err(e) = write_marker_atomic(&marker, acked) {
                        warn!(session_id, error = %e, "uploader: failed to write .uploaded marker");
                    }
                }
                true
            }
            Err(err) => {
                let failure = classify_failure(&err);
                let mut guard = self.inner.state.lock().await;
                if let Some(entry) = guard.get_mut(session_id) {
                    // Push the batch back to the front in original order.
                    for frame in batch.into_iter().rev() {
                        entry.pending.push_front(frame);
                    }
                    let stop = match failure {
                        Failure::Transient => None,
                        Failure::Final(status) => {
                            Some((status, format!("the hub refused the upload: {err}")))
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
                        Failure::RefusedForNow(status) => {
                            let since =
                                *entry.refused_since.get_or_insert_with(std::time::Instant::now);
                            let refused_for = since.elapsed();
                            if refused_for > self.inner.cutover_buffer {
                                Some((
                                    Some(status),
                                    format!(
                                        "the hub answered {status} for {}s, longer than the cutover window of {}s: {err}",
                                        refused_for.as_secs(),
                                        self.inner.cutover_buffer.as_secs()
                                    ),
                                ))
                            } else {
                                warn!(
                                    session_id,
                                    status,
                                    refused_for_secs = refused_for.as_secs(),
                                    window_secs = self.inner.cutover_buffer.as_secs(),
                                    "uploader: the hub refuses the session's upload; retrying for the cutover window"
                                );
                                None
                            }
                        }
                    };
                    if let Some((status, reason)) = stop {
                        tracing::error!(
                            session_id,
                            status,
                            reason = %reason,
                            "uploader: the session's upload has stopped; its frames stay in events.ahr"
                        );
                        let marker = UploadStopped {
                            status,
                            reason,
                            stopped_at: chrono::Utc::now().to_rfc3339(),
                            acknowledged_seq: entry.acknowledged_seq,
                        };
                        let path = stopped_path_for(&self.inner.recordings_dir, session_id);
                        if let Err(e) = write_json_atomic(&path, &marker) {
                            warn!(session_id, error = %e, "uploader: failed to write the .upload-stopped marker");
                        }
                        entry.aborted = true;
                        entry.pending.clear();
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
                    .filter(|(_, s)| !s.aborted && !s.pending.is_empty())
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
                .max(entry.acknowledged_seq);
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
            if entry.pending.is_empty() {
                return Ok(false);
            }
            let take_n = if self.inner.batch_size == 0 {
                entry.pending.len()
            } else {
                self.inner.batch_size.min(entry.pending.len())
            };
            let mut batch = Vec::with_capacity(take_n);
            for _ in 0..take_n {
                if let Some(f) = entry.pending.pop_front() {
                    batch.push(f);
                }
            }
            batch
        };

        let last_seq = batch.last().map(|f| f.seq).unwrap_or(0);
        let body = encode_append_body(&batch, last_seq);
        let result = self.inner.client.recording_append(session_id, &body).await;

        let mut guard = self.inner.state.lock().await;
        let Some(entry) = guard.get_mut(session_id) else {
            return Ok(true);
        };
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
                Ok(true)
            }
            Err(err) => {
                // Push the whole batch back in original order to retry.
                for frame in batch.into_iter().rev() {
                    entry.pending.push_front(frame);
                }
                // A cutover's refusal is retried until the caller's own
                // deadline; only a final one ends the flush at once.
                if matches!(classify_failure(&err), Failure::Final(_)) {
                    entry.aborted = true;
                    entry.pending.clear();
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

fn classify_failure(err: &RestClientError) -> Failure {
    match err {
        // A cutover's transient refusals (see the module documentation).
        RestClientError::ServerError { status, .. }
            if matches!(status.as_u16(), 401 | 403 | 404) =>
        {
            Failure::RefusedForNow(status.as_u16())
        }
        // Any other 4xx: the request itself is wrong; retrying cannot help.
        RestClientError::ServerError { status, .. } if status.is_client_error() => {
            Failure::Final(Some(status.as_u16()))
        }
        // No credential can be had: a refused renewal (the hub issued no
        // recording-upload token) or an unencodable credential. Retrying
        // cannot change either, and retrying until the shutdown deadline is
        // what held a finished session's result past its dispatch window
        // (Self-Hosted-Fleet M4).
        RestClientError::Auth(_) => Failure::Final(None),
        // 5xx and network: retried without a limit.
        _ => Failure::Transient,
    }
}

fn marker_path_for(recordings_dir: &std::path::Path, session_id: &str) -> PathBuf {
    let events = recordings_dir.join(session_id).join("events.ahr");
    let mut s = events.into_os_string();
    s.push(".uploaded");
    PathBuf::from(s)
}

fn stopped_path_for(recordings_dir: &std::path::Path, session_id: &str) -> PathBuf {
    let events = recordings_dir.join(session_id).join("events.ahr");
    let mut s = events.into_os_string();
    s.push(".upload-stopped");
    PathBuf::from(s)
}

/// Why a session's upload stopped for good, if it did: the
/// `<events.ahr>.upload-stopped` marker the uploader writes (see the module
/// documentation). For whatever shows a session's state.
pub fn upload_stopped(recordings_dir: &std::path::Path, session_id: &str) -> Option<UploadStopped> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return None;
    }
    let raw = std::fs::read_to_string(stopped_path_for(recordings_dir, session_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_json_atomic<T: Serialize>(path: &std::path::Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let body = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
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
    let mut guard = uploader.inner.state.lock().await;
    if guard.contains_key(session_id) {
        return;
    }
    let marker_path = marker_path_for(&uploader.inner.recordings_dir, session_id);
    let acked = read_marker(&marker_path).unwrap_or(0);
    guard.insert(
        session_id.to_string(),
        SessionUploadState {
            pending: VecDeque::new(),
            acknowledged_seq: acked,
            backoff_step: 0,
            aborted: false,
            refused_since: None,
            upload_task: None,
            wake: Arc::new(tokio::sync::Notify::new()),
            marker_path,
        },
    );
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

    #[test]
    fn a_cutovers_refusals_are_retried_and_a_bad_request_is_final() {
        let server = |code: u16| RestClientError::ServerError {
            status: reqwest::StatusCode::from_u16(code).unwrap(),
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".into(),
                title: "refused".into(),
                status: Some(code),
                detail: String::new(),
                errors: Default::default(),
            }),
        };
        for code in [401, 403, 404] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::RefusedForNow(code),
                "{code}"
            );
        }
        for code in [400, 409, 413, 422] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::Final(Some(code)),
                "{code}"
            );
        }
        for code in [500, 502, 503] {
            assert_eq!(
                classify_failure(&server(code)),
                Failure::Transient,
                "{code}"
            );
        }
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
